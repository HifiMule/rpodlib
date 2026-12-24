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

use std::{collections::BTreeMap, fs, path::Path};

use crate::{plist, Error, ErrorKind, Result};

/// Thumbnail pixel formats known to libgpod.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum ThumbFormat {
    UyvyLe = 0,
    UyvyBe = 1,
    I420Le = 2,
    I420Be = 3,
    Rgb565Le = 4,
    Rgb565Le90 = 5,
    Rgb565Be = 6,
    Rgb565Be90 = 7,
    Rgb555Le = 8,
    Rgb555Le90 = 9,
    Rgb555Be = 10,
    Rgb555Be90 = 11,
    RecRgb555Le = 12,
    RecRgb555Le90 = 13,
    RecRgb555Be = 14,
    RecRgb555Be90 = 15,
    Rgb888Le = 16,
    Rgb888Le90 = 17,
    Rgb888Be = 18,
    Rgb888Be90 = 19,
    ExperimentalLe = 20,
    ExperimentalBe = 21,
}

impl ThumbFormat {
    pub fn from_sysinfo_pixel_format(
        pixel_format: &str,
        pixel_order_present: bool,
    ) -> Option<Self> {
        match pixel_format {
            "32767579" => Some(Self::UyvyBe),
            "42353635" => Some(Self::Rgb565Be),
            "4C353635" => Some(Self::Rgb565Le),
            "79343230" => Some(Self::I420Le),
            "4C353535" if pixel_order_present => Some(Self::RecRgb555Le),
            "4C353535" => Some(Self::Rgb555Le),
            _ => None,
        }
    }

    /// Numeric discriminant matching libgpod's `ItdbThumbFormat` enum.
    pub fn as_libgpod_value(self) -> i32 {
        self as i32
    }
}

/// Characteristics of one artwork or image format from `SysInfoExtended`.
#[derive(Debug, Clone, PartialEq)]
pub struct ArtworkFormat {
    pub format_id: i32,
    pub width: i32,
    pub height: i32,
    pub format: ThumbFormat,
    pub padding: i32,
    pub crop: bool,
    pub rotation: i32,
    pub back_color: [u8; 4],
    pub display_width: i32,
    pub interlaced: bool,
    pub color_adjustment: i32,
    pub gamma: f64,
    pub associated_format: i32,
    pub row_bytes_alignment: i32,
}

/// Parsed `SysInfoExtended` device capabilities.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SysInfoProperties {
    pub build_id: Option<String>,
    pub connected_bus: Option<String>,
    pub max_transfer_speed: i32,
    pub family_id: i32,
    pub product_type: Option<String>,
    pub firewire_guid: Option<String>,
    pub firewire_version: Option<String>,
    pub artwork_formats: Vec<ArtworkFormat>,
    pub photo_formats: Vec<ArtworkFormat>,
    pub chapter_image_formats: Vec<ArtworkFormat>,
    pub podcasts_supported: bool,
    pub min_itunes_version: Option<String>,
    pub playlist_folders_supported: bool,
    pub serial_number: Option<String>,
    pub updater_family_id: i32,
    pub visible_build_id: Option<String>,
    pub oem_id: i32,
    pub oem_u: i32,
    pub db_version: i32,
    pub shadowdb_version: i32,
    pub min_build_id: Option<String>,
    pub language: Option<String>,
    pub voice_memos_supported: bool,
    pub update_method: i32,
    pub max_fw_blocks: i32,
    pub fw_part_size: i32,
    pub auto_reboot_after_firmware_update: bool,
    pub volume_format: Option<String>,
    pub forced_disk_mode: bool,
    pub bang_folder: bool,
    pub corrupt_data_partition: bool,
    pub corrupt_firmware_partition: bool,
    pub can_flash_backlight: bool,
    pub can_hibernate: bool,
    pub came_with_cd: bool,
    pub supports_sparse_artwork: bool,
    pub max_thumb_file_size: i32,
    pub ram: i32,
    pub hotplug_state: i32,
    pub battery_poll_interval: i32,
    pub sort_fields_supported: bool,
    pub vcard_with_jpeg_supported: bool,
    pub max_file_size_in_gb: i32,
    pub max_tracks: i32,
    pub games_platform_id: i32,
    pub games_platform_version: i32,
    pub rental_clock_bias: i32,
    pub sqlite_db: bool,
}

impl SysInfoProperties {
    /// Parse a `SysInfoExtended` plist from an XML string.
    pub fn from_xml(xml: &str) -> Result<Self> {
        let value = plist::parse_xml(xml)?;
        Self::from_plist_value(&value)
    }

    /// Parse a `SysInfoExtended` plist from disk.
    pub fn from_file(path: impl AsRef<Path>) -> Result<Self> {
        let xml = fs::read_to_string(path)?;
        Self::from_xml(&xml)
    }

    pub fn from_plist_value(value: &plist::Value) -> Result<Self> {
        let plist::Value::Dictionary(dict) = value else {
            return Err(Error::parse(
                ErrorKind::SysInfo,
                "SysInfoExtended root value must be a dictionary",
            ));
        };

        Ok(Self {
            build_id: get_string(dict, "BuildID"),
            connected_bus: get_string(dict, "ConnectedBus"),
            max_transfer_speed: get_i32(dict, "MaxTransferSpeed"),
            family_id: get_i32(dict, "FamilyID"),
            product_type: get_string(dict, "ProductType"),
            firewire_guid: get_string(dict, "FireWireGUID"),
            firewire_version: get_string(dict, "FireWireVersion"),
            artwork_formats: parse_formats_with_fallback(dict, "AlbumArt", "AlbumArt2"),
            photo_formats: parse_formats_with_fallback(
                dict,
                "ImageSpecifications",
                "ImageSpecifications2",
            ),
            chapter_image_formats: parse_formats_with_fallback(
                dict,
                "ChapterImageSpecs",
                "ChapterImageSpecs2",
            ),
            podcasts_supported: get_bool(dict, "PodcastsSupported"),
            min_itunes_version: get_string(dict, "MinITunesVersion"),
            playlist_folders_supported: get_bool(dict, "PlaylistFoldersSupported"),
            serial_number: get_string(dict, "SerialNumber"),
            updater_family_id: get_i32(dict, "UpdaterFamilyID"),
            visible_build_id: get_string(dict, "VisibleBuildID"),
            oem_id: get_i32(dict, "OEMID"),
            oem_u: get_i32(dict, "OEMU"),
            db_version: get_i32(dict, "DBVersion"),
            shadowdb_version: get_i32(dict, "ShadowDBVersion"),
            min_build_id: get_string(dict, "MinBuildID"),
            language: get_string(dict, "Language"),
            voice_memos_supported: get_bool(dict, "VoiceMemosSupported"),
            update_method: get_i32(dict, "UpdateMethod"),
            max_fw_blocks: get_i32(dict, "MaxFWBlocks"),
            fw_part_size: get_i32(dict, "FWPartSize"),
            auto_reboot_after_firmware_update: get_bool(dict, "AutoRebootAfterFirmwareUpdate"),
            volume_format: get_string(dict, "VolumeFormat"),
            forced_disk_mode: get_bool(dict, "ForcedDiskMode"),
            bang_folder: get_bool(dict, "BangFolder"),
            corrupt_data_partition: get_bool(dict, "CorruptDataPartition"),
            corrupt_firmware_partition: get_bool(dict, "CorruptFirmwarePartition"),
            can_flash_backlight: get_bool(dict, "CanFlashBacklight"),
            can_hibernate: get_bool(dict, "CanHibernate"),
            came_with_cd: get_bool(dict, "CameWithCD"),
            supports_sparse_artwork: get_bool(dict, "SupportsSparseArtwork"),
            max_thumb_file_size: get_i32(dict, "MaxThumbFileSize"),
            ram: get_i32(dict, "RAM"),
            hotplug_state: get_i32(dict, "HotPlugState"),
            battery_poll_interval: get_i32(dict, "BatteryPollInterval"),
            sort_fields_supported: get_bool(dict, "SortFieldsSupported"),
            vcard_with_jpeg_supported: get_bool(dict, "vCardWithJPEGSupported"),
            max_file_size_in_gb: get_i32(dict, "MaxFileSizeInGB"),
            max_tracks: get_i32(dict, "MaxTracks"),
            games_platform_id: get_i32(dict, "GamesPlatformID"),
            games_platform_version: get_i32(dict, "GamesPlatformVersion"),
            rental_clock_bias: get_i32(dict, "RentalClockBias"),
            sqlite_db: get_bool(dict, "SQLiteDB"),
        })
    }

    pub fn serial_number(&self) -> Option<&str> {
        self.serial_number.as_deref()
    }

    pub fn firewire_id(&self) -> Option<&str> {
        self.firewire_guid.as_deref()
    }

    pub fn cover_art_formats(&self) -> &[ArtworkFormat] {
        &self.artwork_formats
    }

    pub fn photo_formats(&self) -> &[ArtworkFormat] {
        &self.photo_formats
    }

    pub fn chapter_image_formats(&self) -> &[ArtworkFormat] {
        &self.chapter_image_formats
    }

    pub fn supports_podcast(&self) -> bool {
        self.podcasts_supported
    }

    pub fn firmware_version(&self) -> Option<&str> {
        self.visible_build_id.as_deref()
    }

    pub fn supports_sqlite(&self) -> bool {
        self.sqlite_db
    }

    /// Text dump matching the output of `itdb_sysinfo_properties_dump` from libgpod.
    ///
    /// Each field is printed as `"key: value\n"` in the same order as
    /// `sysinfo_ipod_properties_fields_mapping` followed by one block per artwork,
    /// photo, and chapter-image format using `sysinfo_image_format_fields_mapping`.
    pub fn dump(&self) -> String {
        let mut out = String::new();
        dump_str(&mut out, "BuildID", &self.build_id);
        dump_str(&mut out, "ConnectedBus", &self.connected_bus);
        dump_int(&mut out, "MaxTransferSpeed", self.max_transfer_speed);
        dump_int(&mut out, "FamilyID", self.family_id);
        dump_str(&mut out, "ProductType", &self.product_type);
        dump_str(&mut out, "FireWireGUID", &self.firewire_guid);
        dump_str(&mut out, "FireWireVersion", &self.firewire_version);
        dump_bool(&mut out, "PodcastsSupported", self.podcasts_supported);
        dump_str(&mut out, "MinITunesVersion", &self.min_itunes_version);
        dump_bool(
            &mut out,
            "PlaylistFoldersSupported",
            self.playlist_folders_supported,
        );
        dump_str(&mut out, "SerialNumber", &self.serial_number);
        dump_int(&mut out, "UpdaterFamilyID", self.updater_family_id);
        dump_str(&mut out, "VisibleBuildID", &self.visible_build_id);
        dump_int(&mut out, "OEMID", self.oem_id);
        dump_int(&mut out, "OEMU", self.oem_u);
        dump_int(&mut out, "DBVersion", self.db_version);
        dump_str(&mut out, "MinBuildID", &self.min_build_id);
        dump_str(&mut out, "Language", &self.language);
        dump_bool(&mut out, "VoiceMemosSupported", self.voice_memos_supported);
        dump_int(&mut out, "UpdateMethod", self.update_method);
        dump_int(&mut out, "MaxFWBlocks", self.max_fw_blocks);
        dump_int(&mut out, "FWPartSize", self.fw_part_size);
        dump_bool(
            &mut out,
            "AutoRebootAfterFirmwareUpdate",
            self.auto_reboot_after_firmware_update,
        );
        dump_str(&mut out, "VolumeFormat", &self.volume_format);
        dump_bool(&mut out, "ForcedDiskMode", self.forced_disk_mode);
        dump_bool(&mut out, "BangFolder", self.bang_folder);
        dump_bool(
            &mut out,
            "CorruptDataPartition",
            self.corrupt_data_partition,
        );
        dump_bool(
            &mut out,
            "CorruptFirmwarePartition",
            self.corrupt_firmware_partition,
        );
        dump_bool(&mut out, "CanFlashBacklight", self.can_flash_backlight);
        dump_bool(&mut out, "CanHibernate", self.can_hibernate);
        dump_bool(&mut out, "CameWithCD", self.came_with_cd);
        dump_bool(
            &mut out,
            "SupportsSparseArtwork",
            self.supports_sparse_artwork,
        );
        dump_int(&mut out, "MaxThumbFileSize", self.max_thumb_file_size);
        dump_int(&mut out, "RAM", self.ram);
        dump_int(&mut out, "HotPlugState", self.hotplug_state);
        dump_int(&mut out, "BatteryPollInterval", self.battery_poll_interval);
        dump_bool(&mut out, "SortFieldsSupported", self.sort_fields_supported);
        dump_bool(
            &mut out,
            "vCardWithJPEGSupported",
            self.vcard_with_jpeg_supported,
        );
        dump_int(&mut out, "MaxFileSizeInGB", self.max_file_size_in_gb);
        dump_int(&mut out, "MaxTracks", self.max_tracks);
        dump_int(&mut out, "GamesPlatformID", self.games_platform_id);
        dump_int(
            &mut out,
            "GamesPlatformVersion",
            self.games_platform_version,
        );
        dump_int(&mut out, "RentalClockBias", self.rental_clock_bias);
        dump_bool(&mut out, "SQLiteDB", self.sqlite_db);
        dump_int(&mut out, "ShadowDBVersion", self.shadowdb_version);
        for fmt in &self.artwork_formats {
            dump_artwork_format_to(&mut out, fmt);
        }
        for fmt in &self.photo_formats {
            dump_artwork_format_to(&mut out, fmt);
        }
        for fmt in &self.chapter_image_formats {
            dump_artwork_format_to(&mut out, fmt);
        }
        out
    }
}

fn parse_formats_with_fallback(
    dict: &BTreeMap<String, plist::Value>,
    primary: &str,
    fallback: &str,
) -> Vec<ArtworkFormat> {
    parse_formats_list(dict, primary)
        .filter(|formats| !formats.is_empty())
        .or_else(|| parse_formats_list(dict, fallback).filter(|formats| !formats.is_empty()))
        .unwrap_or_default()
}

fn parse_formats_list(
    dict: &BTreeMap<String, plist::Value>,
    key: &str,
) -> Option<Vec<ArtworkFormat>> {
    let plist::Value::Array(values) = dict.get(key)? else {
        return None;
    };

    let mut formats: Vec<_> = values
        .iter()
        .filter_map(|value| {
            let plist::Value::Dictionary(format_dict) = value else {
                return None;
            };
            parse_artwork_format(format_dict)
        })
        .collect();

    // libgpod prepended each parsed item into a GList, so consumers observed
    // reverse plist order. Preserve that behavior for parity.
    formats.reverse();
    Some(formats)
}

fn parse_artwork_format(dict: &BTreeMap<String, plist::Value>) -> Option<ArtworkFormat> {
    let pixel_format = get_string(dict, "PixelFormat")?;
    let format =
        ThumbFormat::from_sysinfo_pixel_format(&pixel_format, dict.contains_key("PixelOrder"))?;
    let mut row_bytes_alignment = get_i32(dict, "RowBytesAlignment");
    if row_bytes_alignment == 0 && get_bool(dict, "AlignRowBytes") {
        row_bytes_alignment = 4;
    }

    Some(ArtworkFormat {
        format_id: get_i32(dict, "FormatId"),
        width: get_i32(dict, "RenderWidth"),
        height: get_i32(dict, "RenderHeight"),
        format,
        padding: 0,
        crop: get_bool(dict, "Crop"),
        rotation: get_i32(dict, "Rotation"),
        back_color: parse_back_color(get_string(dict, "BackColor").as_deref()),
        display_width: get_i32(dict, "DisplayWidth"),
        interlaced: get_bool(dict, "Interlaced"),
        color_adjustment: get_i32(dict, "ColorAdjustment"),
        gamma: get_f64(dict, "GammaAdjustment"),
        associated_format: get_i32(dict, "AssociatedFormat"),
        row_bytes_alignment,
    })
}

fn get_string(dict: &BTreeMap<String, plist::Value>, key: &str) -> Option<String> {
    match dict.get(key) {
        Some(plist::Value::String(value)) => Some(value.clone()),
        _ => None,
    }
}

fn get_i32(dict: &BTreeMap<String, plist::Value>, key: &str) -> i32 {
    match dict.get(key) {
        Some(plist::Value::Integer(value)) => *value as i32,
        _ => 0,
    }
}

fn get_f64(dict: &BTreeMap<String, plist::Value>, key: &str) -> f64 {
    match dict.get(key) {
        Some(plist::Value::Real(value)) => *value,
        _ => 0.0,
    }
}

fn get_bool(dict: &BTreeMap<String, plist::Value>, key: &str) -> bool {
    match dict.get(key) {
        Some(plist::Value::Boolean(value)) => *value,
        _ => false,
    }
}

fn dump_str(out: &mut String, name: &str, val: &Option<String>) {
    match val {
        Some(s) => out.push_str(&format!("{name}: {s}\n")),
        None => out.push_str(&format!("{name}: (null)\n")),
    }
}

fn dump_int(out: &mut String, name: &str, val: i32) {
    out.push_str(&format!("{name}: {val}\n"));
}

fn dump_bool(out: &mut String, name: &str, val: bool) {
    let s = if val { "true" } else { "false" };
    out.push_str(&format!("{name}: {s}\n"));
}

fn dump_artwork_format_to(out: &mut String, fmt: &ArtworkFormat) {
    dump_int(out, "FormatId", fmt.format_id);
    dump_int(out, "DisplayWidth", fmt.display_width);
    dump_int(out, "RenderWidth", fmt.width);
    dump_int(out, "RenderHeight", fmt.height);
    dump_bool(out, "Interlaced", fmt.interlaced);
    dump_bool(out, "Crop", fmt.crop);
    dump_int(out, "Rotation", fmt.rotation);
    dump_int(out, "ColorAdjustment", fmt.color_adjustment);
    out.push_str(&format!("GammaAdjustment: {:.6}\n", fmt.gamma));
    dump_int(out, "AssociatedFormat", fmt.associated_format);
    dump_int(out, "RowBytesAlignment", fmt.row_bytes_alignment);
    dump_int(out, "PixelFormat", fmt.format.as_libgpod_value());
}

fn parse_back_color(value: Option<&str>) -> [u8; 4] {
    let Some(value) = value else {
        return [0; 4];
    };
    let value = value.trim();
    let value = value
        .strip_prefix("0x")
        .or_else(|| value.strip_prefix("0X"))
        .unwrap_or(value);
    let Ok(color) = u32::from_str_radix(value, 16) else {
        return [0; 4];
    };
    color.to_be_bytes()
}

#[cfg(test)]
mod tests {
    use super::{SysInfoProperties, ThumbFormat};

    #[test]
    fn parses_sysinfo_extended_capabilities() {
        let props = SysInfoProperties::from_xml(
            r#"<?xml version="1.0"?>
<plist version="1.0">
  <dict>
    <key>SerialNumber</key><string>SN123</string>
    <key>FireWireGUID</key><string>0xfeedface</string>
    <key>VisibleBuildID</key><string>10A403</string>
    <key>FamilyID</key><integer>12345</integer>
    <key>DBVersion</key><integer>5</integer>
    <key>ShadowDBVersion</key><integer>7</integer>
    <key>PodcastsSupported</key><true/>
    <key>SupportsSparseArtwork</key><true/>
    <key>SQLiteDB</key><true/>
    <key>AlbumArt</key>
    <array>
      <string>iPhone SysInfoExtended can contain strings here</string>
      <dict>
        <key>FormatId</key><integer>1061</integer>
        <key>DisplayWidth</key><integer>56</integer>
        <key>RenderWidth</key><integer>56</integer>
        <key>RenderHeight</key><integer>56</integer>
        <key>PixelFormat</key><string>4C353635</string>
        <key>BackColor</key><string>00FFAA11</string>
        <key>Crop</key><true/>
        <key>Interlaced</key><false/>
        <key>AlignRowBytes</key><true/>
      </dict>
      <dict>
        <key>FormatId</key><integer>9999</integer>
        <key>PixelFormat</key><string>UNKNOWN</string>
      </dict>
    </array>
  </dict>
</plist>"#,
        )
        .expect("sysinfo parses");

        assert_eq!(props.serial_number(), Some("SN123"));
        assert_eq!(props.firewire_id(), Some("0xfeedface"));
        assert_eq!(props.firmware_version(), Some("10A403"));
        assert!(props.supports_podcast());
        assert!(props.supports_sparse_artwork);
        assert!(props.supports_sqlite());
        assert_eq!(props.family_id, 12345);
        assert_eq!(props.db_version, 5);
        assert_eq!(props.shadowdb_version, 7);

        let [format] = props.cover_art_formats() else {
            panic!("expected one valid artwork format");
        };
        assert_eq!(format.format_id, 1061);
        assert_eq!(format.width, 56);
        assert_eq!(format.height, 56);
        assert_eq!(format.format, ThumbFormat::Rgb565Le);
        assert_eq!(format.back_color, [0, 255, 170, 17]);
        assert!(format.crop);
        assert_eq!(format.row_bytes_alignment, 4);
    }

    #[test]
    fn preserves_libgpod_reverse_artwork_list_order() {
        let props = SysInfoProperties::from_xml(
            r#"<plist><dict>
  <key>AlbumArt</key>
  <array>
    <dict>
      <key>FormatId</key><integer>1</integer>
      <key>PixelFormat</key><string>42353635</string>
    </dict>
    <dict>
      <key>FormatId</key><integer>2</integer>
      <key>PixelFormat</key><string>32767579</string>
    </dict>
  </array>
</dict></plist>"#,
        )
        .expect("sysinfo parses");

        let ids: Vec<_> = props
            .cover_art_formats()
            .iter()
            .map(|format| format.format_id)
            .collect();
        assert_eq!(ids, vec![2, 1]);
        assert_eq!(props.cover_art_formats()[0].format, ThumbFormat::UyvyBe);
        assert_eq!(props.cover_art_formats()[1].format, ThumbFormat::Rgb565Be);
    }

    #[test]
    fn falls_back_to_newer_format_keys_when_primary_has_no_formats() {
        let props = SysInfoProperties::from_xml(
            r#"<plist><dict>
  <key>AlbumArt</key><array></array>
  <key>AlbumArt2</key>
  <array>
    <dict>
      <key>FormatId</key><integer>42</integer>
      <key>PixelFormat</key><string>4C353535</string>
      <key>PixelOrder</key><string>RGB</string>
    </dict>
  </array>
</dict></plist>"#,
        )
        .expect("sysinfo parses");

        assert_eq!(props.cover_art_formats()[0].format_id, 42);
        assert_eq!(
            props.cover_art_formats()[0].format,
            ThumbFormat::RecRgb555Le
        );
    }
}
