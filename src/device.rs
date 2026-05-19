use crate::{ArtworkFormat, IpodInfo, SysInfoProperties, ThumbFormat};

/// iPod generation values matching libgpod's `Itdb_IpodGeneration` enum.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(i32)]
pub enum IpodGeneration {
    Unknown = 0,
    First = 1,
    Second = 2,
    Third = 3,
    Fourth = 4,
    Photo = 5,
    Mobile = 6,
    Mini1 = 7,
    Mini2 = 8,
    Shuffle1 = 9,
    Shuffle2 = 10,
    Shuffle3 = 11,
    Nano1 = 12,
    Nano2 = 13,
    Nano3 = 14,
    Nano4 = 15,
    Video1 = 16,
    Video2 = 17,
    Classic1 = 18,
    Classic2 = 19,
    Touch1 = 20,
    Iphone1 = 21,
    Shuffle4 = 22,
    Touch2 = 23,
    Iphone2 = 24,
    Iphone3 = 25,
    Classic3 = 26,
    Nano5 = 27,
    Touch3 = 28,
    Ipad1 = 29,
    Iphone4 = 30,
    Touch4 = 31,
    Nano6 = 32,
}

impl IpodGeneration {
    pub fn from_libgpod_value(value: i32) -> Option<Self> {
        match value {
            0 => Some(Self::Unknown),
            1 => Some(Self::First),
            2 => Some(Self::Second),
            3 => Some(Self::Third),
            4 => Some(Self::Fourth),
            5 => Some(Self::Photo),
            6 => Some(Self::Mobile),
            7 => Some(Self::Mini1),
            8 => Some(Self::Mini2),
            9 => Some(Self::Shuffle1),
            10 => Some(Self::Shuffle2),
            11 => Some(Self::Shuffle3),
            12 => Some(Self::Nano1),
            13 => Some(Self::Nano2),
            14 => Some(Self::Nano3),
            15 => Some(Self::Nano4),
            16 => Some(Self::Video1),
            17 => Some(Self::Video2),
            18 => Some(Self::Classic1),
            19 => Some(Self::Classic2),
            20 => Some(Self::Touch1),
            21 => Some(Self::Iphone1),
            22 => Some(Self::Shuffle4),
            23 => Some(Self::Touch2),
            24 => Some(Self::Iphone2),
            25 => Some(Self::Iphone3),
            26 => Some(Self::Classic3),
            27 => Some(Self::Nano5),
            28 => Some(Self::Touch3),
            29 => Some(Self::Ipad1),
            30 => Some(Self::Iphone4),
            31 => Some(Self::Touch4),
            32 => Some(Self::Nano6),
            _ => None,
        }
    }

    pub fn as_libgpod_value(self) -> i32 {
        self as i32
    }

    /// libgpod's generation-only SQLite fallback when `SysInfoExtended` is absent.
    pub fn supports_sqlite_without_sysinfo(self) -> bool {
        matches!(
            self,
            Self::Nano5
                | Self::Nano6
                | Self::Touch1
                | Self::Touch2
                | Self::Touch3
                | Self::Touch4
                | Self::Iphone1
                | Self::Iphone2
                | Self::Iphone3
                | Self::Iphone4
                | Self::Ipad1
        )
    }

    /// libgpod's generation fallback for sparse artwork support.
    pub fn supports_sparse_artwork_without_sysinfo(self) -> bool {
        matches!(
            self,
            Self::Nano3
                | Self::Nano4
                | Self::Nano5
                | Self::Nano6
                | Self::Classic1
                | Self::Classic2
                | Self::Classic3
                | Self::Touch1
                | Self::Touch2
                | Self::Touch3
                | Self::Touch4
                | Self::Iphone1
                | Self::Iphone2
                | Self::Iphone3
                | Self::Iphone4
                | Self::Ipad1
        )
    }

    pub fn supports_video(self) -> bool {
        matches!(
            self,
            Self::Nano3
                | Self::Nano4
                | Self::Nano5
                | Self::Video1
                | Self::Video2
                | Self::Classic1
                | Self::Classic2
                | Self::Classic3
                | Self::Touch1
                | Self::Touch2
                | Self::Touch3
                | Self::Touch4
                | Self::Iphone1
                | Self::Iphone2
                | Self::Iphone3
                | Self::Iphone4
                | Self::Ipad1
        )
    }

    pub fn supports_podcast_without_sysinfo(self) -> bool {
        !matches!(
            self,
            Self::Unknown | Self::First | Self::Second | Self::Third | Self::Mobile
        )
    }

    pub fn is_shuffle(self) -> bool {
        matches!(
            self,
            Self::Shuffle1 | Self::Shuffle2 | Self::Shuffle3 | Self::Shuffle4
        )
    }

    pub fn is_iphone_family_without_sysinfo(self) -> bool {
        matches!(
            self,
            Self::Touch1
                | Self::Touch2
                | Self::Touch3
                | Self::Touch4
                | Self::Iphone1
                | Self::Iphone2
                | Self::Iphone3
                | Self::Iphone4
                | Self::Ipad1
        )
    }

    pub fn shadow_db_version_without_sysinfo(self) -> ShadowDbVersion {
        match self {
            Self::Shuffle1 | Self::Shuffle2 => ShadowDbVersion::V1,
            Self::Shuffle3 | Self::Shuffle4 => ShadowDbVersion::V2,
            Self::Unknown
            | Self::First
            | Self::Second
            | Self::Third
            | Self::Fourth
            | Self::Photo
            | Self::Mobile
            | Self::Mini1
            | Self::Mini2
            | Self::Nano1
            | Self::Nano2
            | Self::Nano3
            | Self::Nano4
            | Self::Nano5
            | Self::Nano6
            | Self::Video1
            | Self::Video2
            | Self::Classic1
            | Self::Classic2
            | Self::Classic3
            | Self::Touch1
            | Self::Touch2
            | Self::Touch3
            | Self::Touch4
            | Self::Iphone1
            | Self::Iphone2
            | Self::Iphone3
            | Self::Iphone4
            | Self::Ipad1 => ShadowDbVersion::Unknown,
        }
    }

    pub fn checksum_type_without_sysinfo(self) -> ChecksumType {
        match self {
            Self::Classic1 | Self::Classic2 | Self::Classic3 | Self::Nano3 | Self::Nano4 => {
                ChecksumType::Hash58
            }
            Self::Nano5
            | Self::Touch1
            | Self::Touch2
            | Self::Touch3
            | Self::Iphone1
            | Self::Iphone2
            | Self::Iphone3 => ChecksumType::Hash72,
            Self::Ipad1 | Self::Iphone4 | Self::Touch4 | Self::Nano6 => ChecksumType::HashAb,
            Self::Unknown
            | Self::First
            | Self::Second
            | Self::Third
            | Self::Fourth
            | Self::Photo
            | Self::Mobile
            | Self::Mini1
            | Self::Mini2
            | Self::Shuffle1
            | Self::Shuffle2
            | Self::Shuffle3
            | Self::Shuffle4
            | Self::Nano1
            | Self::Nano2
            | Self::Video1
            | Self::Video2 => ChecksumType::None,
        }
    }
}

/// libgpod's private `ItdbShadowDBVersion` values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ShadowDbVersion {
    Unknown,
    V1,
    V2,
    Other(i32),
}

impl ShadowDbVersion {
    pub fn from_libgpod_value(value: i32) -> Self {
        match value {
            0 => Self::Unknown,
            1 => Self::V1,
            2 => Self::V2,
            other => Self::Other(other),
        }
    }

    pub fn as_libgpod_value(self) -> i32 {
        match self {
            Self::Unknown => 0,
            Self::V1 => 1,
            Self::V2 => 2,
            Self::Other(value) => value,
        }
    }
}

/// libgpod's private `ItdbChecksumType` values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ChecksumType {
    Unknown,
    None,
    Hash58,
    Hash72,
    HashAb,
}

impl ChecksumType {
    pub fn from_sysinfo_db_version(db_version: i32) -> Self {
        match db_version {
            0..=2 => Self::None,
            3 => Self::Hash58,
            4 => Self::Hash72,
            5 => Self::HashAb,
            _ => Self::Unknown,
        }
    }

    pub fn as_libgpod_value(self) -> i32 {
        match self {
            Self::Unknown => -1,
            Self::None => 0,
            Self::Hash58 => 1,
            Self::Hash72 => 2,
            Self::HashAb => 3,
        }
    }
}

/// Read-only capability view for an iPod generation plus optional parsed sysinfo.
#[derive(Debug, Clone, Copy)]
pub struct DeviceCapabilities<'a> {
    generation: IpodGeneration,
    sysinfo: Option<&'a SysInfoProperties>,
}

impl<'a> DeviceCapabilities<'a> {
    pub fn new(generation: IpodGeneration) -> Self {
        Self {
            generation,
            sysinfo: None,
        }
    }

    pub fn with_sysinfo(generation: IpodGeneration, sysinfo: &'a SysInfoProperties) -> Self {
        Self {
            generation,
            sysinfo: Some(sysinfo),
        }
    }

    pub fn from_ipod_info(info: &IpodInfo) -> Self {
        Self::new(info.generation)
    }

    pub fn from_ipod_info_with_sysinfo(info: &IpodInfo, sysinfo: &'a SysInfoProperties) -> Self {
        Self::with_sysinfo(info.generation, sysinfo)
    }

    pub fn generation(&self) -> IpodGeneration {
        self.generation
    }

    /// Cover-art formats. Parsed `SysInfoExtended` data takes precedence.
    pub fn cover_art_formats(&self) -> Vec<ArtworkFormat> {
        if let Some(sysinfo) = self.sysinfo {
            sysinfo.cover_art_formats().to_vec()
        } else {
            fallback_cover_art_formats(self.generation).to_vec()
        }
    }

    /// Photo formats. Parsed `SysInfoExtended` data takes precedence.
    pub fn photo_formats(&self) -> Vec<ArtworkFormat> {
        if let Some(sysinfo) = self.sysinfo {
            sysinfo.photo_formats().to_vec()
        } else {
            fallback_photo_formats(self.generation).to_vec()
        }
    }

    /// Chapter-image formats. Parsed `SysInfoExtended` data takes precedence.
    pub fn chapter_image_formats(&self) -> Vec<ArtworkFormat> {
        if let Some(sysinfo) = self.sysinfo {
            sysinfo.chapter_image_formats().to_vec()
        } else {
            fallback_chapter_image_formats(self.generation).to_vec()
        }
    }

    pub fn supports_artwork(&self) -> bool {
        !self.cover_art_formats().is_empty()
    }

    pub fn supports_photo(&self) -> bool {
        !self.photo_formats().is_empty()
    }

    pub fn supports_chapter_image(&self) -> bool {
        !self.chapter_image_formats().is_empty()
    }

    pub fn supports_sqlite(&self) -> bool {
        if let Some(sysinfo) = self.sysinfo {
            sysinfo.supports_sqlite()
        } else {
            self.generation.supports_sqlite_without_sysinfo()
        }
    }

    pub fn supports_sparse_artwork(&self) -> bool {
        self.sysinfo
            .is_some_and(|sysinfo| sysinfo.supports_sparse_artwork)
            || self.generation.supports_sparse_artwork_without_sysinfo()
    }

    pub fn supports_compressed_itunesdb(&self) -> bool {
        self.supports_sqlite()
    }

    pub fn supports_video(&self) -> bool {
        self.generation.supports_video()
    }

    pub fn supports_podcast(&self) -> bool {
        if let Some(sysinfo) = self.sysinfo {
            sysinfo.supports_podcast()
        } else {
            self.generation.supports_podcast_without_sysinfo()
        }
    }

    pub fn is_shuffle(&self) -> bool {
        self.generation.is_shuffle()
    }

    pub fn is_iphone_family(&self) -> bool {
        if let Some(sysinfo) = self.sysinfo {
            sysinfo.family_id >= 10000
        } else {
            self.generation.is_iphone_family_without_sysinfo()
        }
    }

    pub fn shadow_db_version(&self) -> ShadowDbVersion {
        let version = self
            .sysinfo
            .map(|sysinfo| sysinfo.shadowdb_version)
            .unwrap_or(0);

        if version != 0 {
            ShadowDbVersion::from_libgpod_value(version)
        } else {
            self.generation.shadow_db_version_without_sysinfo()
        }
    }

    pub fn checksum_type(&self) -> ChecksumType {
        self.sysinfo.map_or_else(
            || self.generation.checksum_type_without_sysinfo(),
            |sysinfo| ChecksumType::from_sysinfo_db_version(sysinfo.db_version),
        )
    }
}

/// Fallback cover-art formats for devices without `SysInfoExtended`.
pub fn fallback_cover_art_formats(generation: IpodGeneration) -> &'static [ArtworkFormat] {
    artwork_capabilities(generation)
        .map(|capabilities| capabilities.cover_art)
        .unwrap_or(&[])
}

/// Fallback photo formats for devices without `SysInfoExtended`.
pub fn fallback_photo_formats(generation: IpodGeneration) -> &'static [ArtworkFormat] {
    artwork_capabilities(generation)
        .map(|capabilities| capabilities.photo)
        .unwrap_or(&[])
}

/// Fallback chapter-image formats for devices without `SysInfoExtended`.
pub fn fallback_chapter_image_formats(generation: IpodGeneration) -> &'static [ArtworkFormat] {
    artwork_capabilities(generation)
        .map(|capabilities| capabilities.chapter_image)
        .unwrap_or(&[])
}

#[derive(Debug, Clone, Copy)]
struct ArtworkCapabilities {
    cover_art: &'static [ArtworkFormat],
    photo: &'static [ArtworkFormat],
    chapter_image: &'static [ArtworkFormat],
}

fn artwork_capabilities(generation: IpodGeneration) -> Option<ArtworkCapabilities> {
    let capabilities = match generation {
        IpodGeneration::Photo => ArtworkCapabilities {
            cover_art: IPOD_PHOTO_COVER_ART_INFO,
            photo: IPOD_PHOTO_PHOTO_INFO,
            chapter_image: &[],
        },
        IpodGeneration::Video1 | IpodGeneration::Video2 => ArtworkCapabilities {
            cover_art: IPOD_VIDEO_COVER_ART_INFO,
            photo: IPOD_VIDEO_PHOTO_INFO,
            chapter_image: &[],
        },
        IpodGeneration::Nano1 | IpodGeneration::Nano2 => ArtworkCapabilities {
            cover_art: IPOD_NANO_COVER_ART_INFO,
            photo: IPOD_NANO_PHOTO_INFO,
            chapter_image: &[],
        },
        IpodGeneration::Nano3 => CLASSIC_1_ARTWORK_CAPABILITIES,
        IpodGeneration::Nano4 => ArtworkCapabilities {
            cover_art: IPOD_NANO4G_COVER_ART_INFO,
            photo: IPOD_NANO4G_PHOTO_INFO,
            chapter_image: IPOD_NANO4G_CHAPTER_IMAGE_INFO,
        },
        IpodGeneration::Nano5 => ArtworkCapabilities {
            cover_art: IPOD_NANO5G_COVER_ART_INFO,
            photo: IPOD_NANO5G_PHOTO_INFO,
            chapter_image: &[],
        },
        IpodGeneration::Classic1 | IpodGeneration::Classic2 | IpodGeneration::Classic3 => {
            CLASSIC_1_ARTWORK_CAPABILITIES
        }
        IpodGeneration::Touch1
        | IpodGeneration::Touch2
        | IpodGeneration::Touch3
        | IpodGeneration::Iphone1
        | IpodGeneration::Iphone2
        | IpodGeneration::Iphone3 => ArtworkCapabilities {
            cover_art: IPOD_TOUCH_1_COVER_ART_INFO,
            photo: IPOD_TOUCH_1_PHOTO_INFO,
            chapter_image: &[],
        },
        IpodGeneration::Mobile => ArtworkCapabilities {
            cover_art: IPOD_MOBILE_1_COVER_ART_INFO,
            photo: &[],
            chapter_image: &[],
        },
        _ => return None,
    };
    Some(capabilities)
}

const CLASSIC_1_ARTWORK_CAPABILITIES: ArtworkCapabilities = ArtworkCapabilities {
    cover_art: IPOD_CLASSIC_1_COVER_ART_INFO,
    photo: IPOD_CLASSIC_1_PHOTO_INFO,
    chapter_image: IPOD_CLASSIC_1_CHAPTER_IMAGE_INFO,
};

const fn artwork(format_id: i32, width: i32, height: i32, format: ThumbFormat) -> ArtworkFormat {
    ArtworkFormat {
        format_id,
        width,
        height,
        format,
        padding: 0,
        crop: false,
        rotation: 0,
        back_color: [0; 4],
        display_width: 0,
        interlaced: false,
        color_adjustment: 0,
        gamma: 0.0,
        associated_format: 0,
        row_bytes_alignment: 0,
    }
}

const fn artwork_with_padding(
    format_id: i32,
    width: i32,
    height: i32,
    format: ThumbFormat,
    padding: i32,
) -> ArtworkFormat {
    let mut value = artwork(format_id, width, height, format);
    value.padding = padding;
    value
}

const fn artwork_with_padding_and_crop(
    format_id: i32,
    width: i32,
    height: i32,
    format: ThumbFormat,
    padding: i32,
    crop: bool,
) -> ArtworkFormat {
    let mut value = artwork_with_padding(format_id, width, height, format, padding);
    value.crop = crop;
    value
}

// These slices are already in libgpod's observable GList order. The original C
// tables were declared in the opposite order and then returned with g_list_prepend.
const IPOD_PHOTO_COVER_ART_INFO: &[ArtworkFormat] = &[
    artwork(1016, 140, 140, ThumbFormat::Rgb565Le),
    artwork(1017, 56, 56, ThumbFormat::Rgb565Le),
];

const IPOD_PHOTO_PHOTO_INFO: &[ArtworkFormat] = &[
    artwork(1019, 720, 480, ThumbFormat::UyvyBe),
    artwork(1013, 220, 176, ThumbFormat::Rgb565Be90),
    artwork(1015, 130, 88, ThumbFormat::Rgb565Le),
    artwork(1009, 42, 30, ThumbFormat::Rgb565Le),
];

const IPOD_NANO_COVER_ART_INFO: &[ArtworkFormat] = &[
    artwork(1027, 100, 100, ThumbFormat::Rgb565Le),
    artwork(1031, 42, 42, ThumbFormat::Rgb565Le),
];

const IPOD_NANO_PHOTO_INFO: &[ArtworkFormat] = &[
    artwork(1023, 176, 132, ThumbFormat::Rgb565Be),
    artwork(1032, 42, 37, ThumbFormat::Rgb565Le),
];

const IPOD_NANO4G_COVER_ART_INFO: &[ArtworkFormat] = &[
    artwork(1084, 240, 240, ThumbFormat::Rgb565Le),
    artwork(1078, 80, 80, ThumbFormat::Rgb565Le),
    artwork(1074, 50, 50, ThumbFormat::Rgb565Le),
    artwork(1071, 240, 240, ThumbFormat::Rgb565Le),
    artwork(1068, 128, 128, ThumbFormat::Rgb565Le),
    artwork(1055, 128, 128, ThumbFormat::Rgb565Le),
];

const IPOD_NANO4G_PHOTO_INFO: &[ArtworkFormat] = &[
    artwork(1083, 240, 320, ThumbFormat::Rgb565Le),
    artwork(1079, 80, 80, ThumbFormat::Rgb565Le),
    artwork(1066, 64, 64, ThumbFormat::Rgb565Le),
    artwork(1024, 320, 240, ThumbFormat::Rgb565Le),
];

const IPOD_NANO4G_CHAPTER_IMAGE_INFO: &[ArtworkFormat] =
    &[artwork(1071, 240, 240, ThumbFormat::Rgb565Le)];

const IPOD_NANO5G_COVER_ART_INFO: &[ArtworkFormat] = &[
    artwork(1074, 50, 50, ThumbFormat::Rgb565Le),
    artwork(1073, 240, 240, ThumbFormat::Rgb565Le),
    artwork(1078, 80, 80, ThumbFormat::Rgb565Le),
    artwork(1056, 128, 128, ThumbFormat::Rgb565Le),
];

const IPOD_NANO5G_PHOTO_INFO: &[ArtworkFormat] = &[
    artwork(1066, 64, 64, ThumbFormat::Rgb565Le),
    artwork(1079, 80, 80, ThumbFormat::Rgb565Le),
    artwork(1087, 384, 384, ThumbFormat::Rgb565Le),
];

const IPOD_VIDEO_COVER_ART_INFO: &[ArtworkFormat] = &[
    artwork(1029, 200, 200, ThumbFormat::Rgb565Le),
    artwork(1028, 100, 100, ThumbFormat::Rgb565Le),
];

const IPOD_VIDEO_PHOTO_INFO: &[ArtworkFormat] = &[
    artwork(1019, 720, 480, ThumbFormat::UyvyBe),
    artwork(1024, 320, 240, ThumbFormat::Rgb565Le),
    artwork(1015, 130, 88, ThumbFormat::Rgb565Le),
    artwork(1036, 50, 41, ThumbFormat::Rgb565Le),
];

const IPOD_MOBILE_1_COVER_ART_INFO: &[ArtworkFormat] = &[
    artwork(2003, 150, 150, ThumbFormat::Rgb565Be),
    artwork(2002, 50, 50, ThumbFormat::Rgb565Be),
];

const IPOD_TOUCH_1_COVER_ART_INFO: &[ArtworkFormat] = &[
    artwork_with_padding(3007, 88, 88, ThumbFormat::Rgb555Le, 16384),
    artwork_with_padding(3006, 56, 56, ThumbFormat::Rgb555Le, 8192),
    artwork(3005, 320, 320, ThumbFormat::Rgb555Le),
    artwork(3003, 64, 64, ThumbFormat::RecRgb555Le),
    artwork(3002, 128, 128, ThumbFormat::RecRgb555Le),
    artwork(3001, 256, 256, ThumbFormat::RecRgb555Le),
];

const IPOD_TOUCH_1_PHOTO_INFO: &[ArtworkFormat] = &[
    artwork(3008, 640, 480, ThumbFormat::Rgb555Le),
    artwork(3009, 160, 120, ThumbFormat::Rgb555Le),
    artwork_with_padding_and_crop(3011, 80, 79, ThumbFormat::Rgb555Le, 0, true),
    artwork_with_padding_and_crop(3004, 56, 55, ThumbFormat::Rgb555Le, 8192, true),
];

const IPOD_CLASSIC_1_COVER_ART_INFO: &[ArtworkFormat] = &[
    artwork(1060, 320, 320, ThumbFormat::Rgb565Le),
    artwork(1068, 128, 128, ThumbFormat::Rgb565Le),
    artwork(1055, 128, 128, ThumbFormat::Rgb565Le),
    artwork(1061, 56, 56, ThumbFormat::Rgb565Le),
];

const IPOD_CLASSIC_1_PHOTO_INFO: &[ArtworkFormat] = &[
    artwork(1066, 64, 64, ThumbFormat::Rgb565Le),
    artwork(1024, 320, 240, ThumbFormat::Rgb565Le),
    artwork(1067, 720, 480, ThumbFormat::I420Le),
];

const IPOD_CLASSIC_1_CHAPTER_IMAGE_INFO: &[ArtworkFormat] = &[
    artwork(1029, 200, 200, ThumbFormat::Rgb565Le),
    artwork(1055, 128, 128, ThumbFormat::Rgb565Le),
];

#[cfg(test)]
mod tests {
    use super::{
        fallback_chapter_image_formats, fallback_cover_art_formats, ChecksumType,
        DeviceCapabilities, IpodGeneration, ShadowDbVersion,
    };
    use crate::{ArtworkFormat, SysInfoProperties, ThumbFormat};

    #[test]
    fn fallback_cover_art_preserves_libgpod_list_order() {
        let ids: Vec<_> = fallback_cover_art_formats(IpodGeneration::Photo)
            .iter()
            .map(|format| format.format_id)
            .collect();
        assert_eq!(ids, vec![1016, 1017]);
    }

    #[test]
    fn nano3_uses_classic_fallback_chapter_formats() {
        let ids: Vec<_> = fallback_chapter_image_formats(IpodGeneration::Nano3)
            .iter()
            .map(|format| format.format_id)
            .collect();
        assert_eq!(ids, vec![1029, 1055]);
    }

    #[test]
    fn touch_padding_and_crop_values_are_preserved() {
        let capabilities = DeviceCapabilities::new(IpodGeneration::Touch1);
        let cover = capabilities.cover_art_formats();
        assert_eq!(cover[0].format_id, 3007);
        assert_eq!(cover[0].padding, 16384);
        assert_eq!(cover[1].format_id, 3006);
        assert_eq!(cover[1].padding, 8192);

        let photos = capabilities.photo_formats();
        assert_eq!(photos[2].format_id, 3011);
        assert!(photos[2].crop);
        assert_eq!(photos[3].format_id, 3004);
        assert_eq!(photos[3].padding, 8192);
        assert!(photos[3].crop);
    }

    #[test]
    fn sysinfo_formats_take_precedence_over_generation_fallbacks() {
        let sysinfo = SysInfoProperties {
            artwork_formats: vec![ArtworkFormat {
                format_id: 42,
                width: 1,
                height: 1,
                format: ThumbFormat::Rgb565Le,
                padding: 0,
                crop: false,
                rotation: 0,
                back_color: [0; 4],
                display_width: 0,
                interlaced: false,
                color_adjustment: 0,
                gamma: 0.0,
                associated_format: 0,
                row_bytes_alignment: 0,
            }],
            ..SysInfoProperties::default()
        };

        let capabilities = DeviceCapabilities::with_sysinfo(IpodGeneration::Photo, &sysinfo);
        let cover = capabilities.cover_art_formats();
        assert_eq!(cover.len(), 1);
        assert_eq!(cover[0].format_id, 42);
    }

    #[test]
    fn capability_helpers_match_generation_fallback_rules() {
        let classic = DeviceCapabilities::new(IpodGeneration::Classic1);
        assert!(classic.supports_artwork());
        assert!(classic.supports_photo());
        assert!(classic.supports_chapter_image());
        assert!(classic.supports_sparse_artwork());
        assert!(!classic.supports_sqlite());
        assert!(classic.supports_video());
        assert!(classic.supports_podcast());
        assert!(!classic.is_shuffle());
        assert!(!classic.is_iphone_family());

        let nano6 = DeviceCapabilities::new(IpodGeneration::Nano6);
        assert!(!nano6.supports_artwork());
        assert!(nano6.supports_sparse_artwork());
        assert!(nano6.supports_sqlite());
        assert!(!nano6.supports_video());
        assert!(nano6.supports_podcast());

        let shuffle = DeviceCapabilities::new(IpodGeneration::Shuffle3);
        assert!(shuffle.is_shuffle());
        assert!(shuffle.supports_podcast());

        let iphone = DeviceCapabilities::new(IpodGeneration::Iphone4);
        assert!(iphone.is_iphone_family());

        let mobile = DeviceCapabilities::new(IpodGeneration::Mobile);
        assert!(!mobile.supports_podcast());
        assert!(!mobile.is_iphone_family());
    }

    #[test]
    fn sysinfo_sqlite_does_not_fall_back_to_generation_when_present() {
        let sysinfo = SysInfoProperties {
            sqlite_db: false,
            ..SysInfoProperties::default()
        };

        let capabilities = DeviceCapabilities::with_sysinfo(IpodGeneration::Nano6, &sysinfo);
        assert!(!capabilities.supports_sqlite());
    }

    #[test]
    fn sysinfo_podcast_and_family_values_take_precedence() {
        let sysinfo = SysInfoProperties {
            podcasts_supported: false,
            family_id: 10_000,
            ..SysInfoProperties::default()
        };

        let capabilities = DeviceCapabilities::with_sysinfo(IpodGeneration::Classic1, &sysinfo);
        assert!(!capabilities.supports_podcast());
        assert!(capabilities.is_iphone_family());
    }

    #[test]
    fn shadow_db_version_matches_generation_fallback_rules() {
        assert_eq!(
            DeviceCapabilities::new(IpodGeneration::Classic1).shadow_db_version(),
            ShadowDbVersion::Unknown
        );
        assert_eq!(
            DeviceCapabilities::new(IpodGeneration::Shuffle1).shadow_db_version(),
            ShadowDbVersion::V1
        );
        assert_eq!(
            DeviceCapabilities::new(IpodGeneration::Shuffle2).shadow_db_version(),
            ShadowDbVersion::V1
        );
        assert_eq!(
            DeviceCapabilities::new(IpodGeneration::Shuffle3).shadow_db_version(),
            ShadowDbVersion::V2
        );
        assert_eq!(
            DeviceCapabilities::new(IpodGeneration::Shuffle4).shadow_db_version(),
            ShadowDbVersion::V2
        );
    }

    #[test]
    fn shadow_db_version_uses_nonzero_sysinfo_value() {
        let sysinfo = SysInfoProperties {
            shadowdb_version: 1,
            ..SysInfoProperties::default()
        };
        let capabilities = DeviceCapabilities::with_sysinfo(IpodGeneration::Classic1, &sysinfo);
        assert_eq!(capabilities.shadow_db_version(), ShadowDbVersion::V1);
    }

    #[test]
    fn shadow_db_version_zero_sysinfo_falls_back_to_generation() {
        let sysinfo = SysInfoProperties {
            shadowdb_version: 0,
            ..SysInfoProperties::default()
        };
        let capabilities = DeviceCapabilities::with_sysinfo(IpodGeneration::Shuffle3, &sysinfo);
        assert_eq!(capabilities.shadow_db_version(), ShadowDbVersion::V2);
    }

    #[test]
    fn shadow_db_version_preserves_unknown_nonzero_sysinfo_value() {
        let sysinfo = SysInfoProperties {
            shadowdb_version: 7,
            ..SysInfoProperties::default()
        };
        let capabilities = DeviceCapabilities::with_sysinfo(IpodGeneration::Shuffle2, &sysinfo);
        assert_eq!(capabilities.shadow_db_version(), ShadowDbVersion::Other(7));
        assert_eq!(capabilities.shadow_db_version().as_libgpod_value(), 7);
    }

    #[test]
    fn checksum_type_matches_generation_fallback_rules() {
        assert_eq!(
            DeviceCapabilities::new(IpodGeneration::Nano3).checksum_type(),
            ChecksumType::Hash58
        );
        assert_eq!(
            DeviceCapabilities::new(IpodGeneration::Nano5).checksum_type(),
            ChecksumType::Hash72
        );
        assert_eq!(
            DeviceCapabilities::new(IpodGeneration::Nano6).checksum_type(),
            ChecksumType::HashAb
        );
        assert_eq!(
            DeviceCapabilities::new(IpodGeneration::Video1).checksum_type(),
            ChecksumType::None
        );
    }

    #[test]
    fn checksum_type_uses_sysinfo_db_version_when_present() {
        let sysinfo = SysInfoProperties {
            db_version: 4,
            ..SysInfoProperties::default()
        };
        let capabilities = DeviceCapabilities::with_sysinfo(IpodGeneration::Nano3, &sysinfo);
        assert_eq!(capabilities.checksum_type(), ChecksumType::Hash72);

        let sysinfo = SysInfoProperties {
            db_version: 6,
            ..SysInfoProperties::default()
        };
        let capabilities = DeviceCapabilities::with_sysinfo(IpodGeneration::Nano3, &sysinfo);
        assert_eq!(capabilities.checksum_type(), ChecksumType::Unknown);
    }
}
