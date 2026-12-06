use crate::RateLimit;

use super::{SettingsCacheLimit, SettingsChange, SettingsField, SettingsModel, SettingsSection};

const MIB: u64 = 1 << 20;
const GIB: u64 = 1 << 30;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum EditField {
    Audio,
    Download,
    Upload,
    MaxPeers,
    Proxy,
    CacheLimit,
}

impl EditField {
    pub(super) const ALL: [Self; 6] = [
        Self::Audio,
        Self::Download,
        Self::Upload,
        Self::MaxPeers,
        Self::Proxy,
        Self::CacheLimit,
    ];

    pub(super) const fn field(self) -> SettingsField {
        match self {
            Self::Audio => SettingsField::Audio,
            Self::Download => SettingsField::Download,
            Self::Upload => SettingsField::Upload,
            Self::MaxPeers => SettingsField::MaxPeers,
            Self::Proxy => SettingsField::Proxy,
            Self::CacheLimit => SettingsField::CacheLimit,
        }
    }

    pub(super) const fn placeholder(self) -> &'static str {
        match self {
            Self::Audio => "Авто",
            Self::Download | Self::Upload => "МиБ/с",
            Self::MaxPeers => "От 1 до 4096",
            Self::Proxy => "Прямое соединение",
            Self::CacheLimit => "ГиБ",
        }
    }

    pub(super) fn value(self, model: &SettingsModel) -> String {
        fn rate(limit: RateLimit) -> String {
            match limit {
                RateLimit::Bps(bytes) => format_units(bytes, MIB),
                _ => String::new(),
            }
        }

        match self {
            Self::Audio => model.values.audio.clone().unwrap_or_default(),
            Self::Download => rate(model.values.download),
            Self::Upload => rate(model.values.upload),
            Self::MaxPeers => model.values.max_peers.to_string(),
            Self::Proxy => model.values.proxy.clone().unwrap_or_default(),
            Self::CacheLimit => match model.values.cache_limit {
                SettingsCacheLimit::Auto => String::new(),
                SettingsCacheLimit::Fixed(bytes) => format_units(bytes, GIB),
            },
        }
    }

    pub(super) fn parse(self, value: &str) -> Result<SettingsChange, &'static str> {
        let value = value.trim();
        let optional = || (!value.is_empty()).then(|| value.to_owned());
        Ok(match self {
            Self::Audio => {
                if !value.is_empty() && !valid_language(value) {
                    return Err("Введите код языка, например ru, en или pt-BR.");
                }
                SettingsChange::Audio(optional())
            }
            Self::Proxy => SettingsChange::Proxy(optional()),
            Self::Download | Self::Upload => {
                let bytes = parse_units(value, MIB)
                    .filter(|&bytes| (16_384..=u64::from(u32::MAX)).contains(&bytes))
                    .ok_or("Введите скорость от 0,015625 МиБ/с и меньше 4096 МиБ/с.")?;
                let limit = RateLimit::Bps(bytes);
                if self == Self::Download {
                    SettingsChange::Download(limit)
                } else {
                    SettingsChange::Upload(limit)
                }
            }
            Self::MaxPeers => {
                let peers = value
                    .parse::<u16>()
                    .ok()
                    .filter(|value| (1..=4096).contains(value))
                    .ok_or("Введите целое число от 1 до 4096.")?;
                SettingsChange::MaxPeers(peers)
            }
            Self::CacheLimit => {
                let bytes = parse_units(value, GIB)
                    .filter(|&bytes| (MIB..=i64::MAX as u64).contains(&bytes))
                    .ok_or("Введите объём в ГиБ. Минимальный размер — 1 МиБ (0,0009765625 ГиБ).")?;
                SettingsChange::CacheLimit(SettingsCacheLimit::Fixed(bytes))
            }
        })
    }
}

fn valid_language(value: &str) -> bool {
    let mut parts = value.split('-');
    let primary = parts.next().unwrap_or_default();
    value.len() <= 35
        && (2..=3).contains(&primary.len())
        && primary.bytes().all(|byte| byte.is_ascii_alphabetic())
        && parts.all(|part| {
            (1..=8).contains(&part.len()) && part.bytes().all(|byte| byte.is_ascii_alphanumeric())
        })
}

#[derive(Default)]
pub(super) struct Draft {
    pub(super) baseline: String,
    pub(super) submitted: Option<String>,
}

impl Draft {
    pub(super) fn synchronize(&mut self, current: &str, incoming: String) -> bool {
        if self.baseline == incoming {
            return false;
        }
        let replace = current == self.baseline || self.submitted.as_deref() == Some(current);
        self.baseline = incoming;
        self.submitted = None;
        replace
    }
}

/// Retain exact byte counts from manually edited settings when displaying units.
fn format_units(bytes: u64, unit: u64) -> String {
    let mut formatted = (bytes / unit).to_string();
    let mut remaining = bytes % unit;
    if remaining != 0 {
        formatted.push(',');
        while remaining != 0 {
            remaining *= 10;
            formatted.push(char::from(b'0' + (remaining / unit) as u8));
            remaining %= unit;
        }
    }
    formatted
}

fn parse_units(value: &str, unit: u64) -> Option<u64> {
    let (whole, fraction) = value.split_once([',', '.']).unwrap_or((value, ""));
    if whole.is_empty() && fraction.is_empty()
        || !whole.bytes().all(|byte| byte.is_ascii_digit())
        || !fraction.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    let whole = if whole.is_empty() {
        0
    } else {
        whole.parse::<u64>().ok()?
    };
    let bytes = whole.checked_mul(unit)?;
    let fraction = fraction.trim_end_matches('0');
    if fraction.is_empty() {
        return Some(bytes);
    }
    let precision = u32::try_from(fraction.len()).ok()?;
    // Cancel common powers of two before scaling, including at the finest
    // precision needed to round-trip an exact fraction of a GiB.
    let shift = precision.min(unit.trailing_zeros());
    let denominator = 10_u128.checked_pow(precision)? >> shift;
    let scaled = fraction
        .parse::<u128>()
        .ok()?
        .checked_mul(u128::from(unit >> shift))?;
    let rounded_bytes = scaled.checked_add(denominator / 2)? / denominator;
    bytes.checked_add(rounded_bytes.try_into().ok()?)
}

pub(super) fn disk_value(bytes: Option<u64>) -> String {
    bytes.map_or_else(
        || "Нет данных".into(),
        |bytes| {
            let hundredths = (u128::from(bytes) * 100 + u128::from(GIB / 2)) / u128::from(GIB);
            if bytes > 0 && hundredths == 0 {
                return "< 0,01 ГиБ".into();
            }
            format!("{},{:02} ГиБ", hundredths / 100, hundredths % 100)
        },
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Setting {
    Field(SettingsField),
    Providers,
    Disk,
    ClearCache,
    DownloadsFolder,
    ClearDownloads,
    ClearHistory,
    Config,
    Application,
    Notices,
    Reset(SettingsSection),
}

impl Setting {
    pub(super) const fn title(self) -> &'static str {
        match self {
            Self::Field(field) => match field {
                SettingsField::Theme => "Тема",
                SettingsField::Player => "Плеер",
                SettingsField::Quality => "Качество видео",
                SettingsField::Audio => "Язык аудио",
                SettingsField::Subtitles => "Субтитры",
                SettingsField::PrefetchNextEpisode => "Предзагрузка следующей серии",
                SettingsField::CatalogEnabled => "Внешний каталог",
                SettingsField::TorrentsEnabled => "Обмен BitTorrent",
                SettingsField::Download => "Лимит загрузки",
                SettingsField::Upload => "Лимит отдачи",
                SettingsField::MaxPeers => "Максимум пиров",
                SettingsField::Proxy => "Прокси",
                SettingsField::CacheLimit => "Размер кэша",
                SettingsField::CacheFolder => "Папка кэша",
            },
            Self::Providers => "Поставщики данных",
            Self::Disk => "Место на диске",
            Self::ClearCache => "Очистка кэша",
            Self::DownloadsFolder => "Папка скачанного",
            Self::ClearDownloads => "Скачанные видео",
            Self::ClearHistory => "Очистка истории",
            Self::Config => "Файл настроек",
            Self::Application => "Kadr",
            Self::Notices => "Лицензии сторонних компонентов",
            Self::Reset(_) => "Сброс настроек раздела",
        }
    }

    fn keywords(self) -> &'static str {
        match self {
            Self::Field(field) => match field {
                SettingsField::Theme => {
                    "оформление внешний вид системная светлая тёмная темная theme"
                }
                SettingsField::Player => "mpv vlc браузер player",
                SettingsField::Quality => "разрешение 720p 1080p 2160p 4k",
                SettingsField::Audio => "звук озвучка дорожка",
                SettingsField::PrefetchNextEpisode => "следующий эпизод буфер",
                SettingsField::CatalogEnabled => "trakt popcorn метаданные",
                SettingsField::TorrentsEnabled => "торрент torrent согласие",
                SettingsField::Download => "скачивание скорость миБ",
                SettingsField::Upload => "выгрузка скорость раздача миБ",
                SettingsField::MaxPeers => "лимит соединения участники",
                SettingsField::Proxy => "proxy http https socks5",
                SettingsField::CacheLimit => "лимит объём гиб",
                SettingsField::CacheFolder => "каталог путь директория кеша",
                SettingsField::Subtitles => "",
            },
            Self::Providers => "trakt popcorn источники атрибуция",
            Self::Disk => "занято свободно объём",
            Self::ClearCache => "очистить удалить кеш",
            Self::DownloadsFolder => "каталог путь директория загрузок",
            Self::ClearDownloads => "очистить скачанное удалить загрузки",
            Self::ClearHistory => "очистить удалить просмотры",
            Self::Config => "settings.toml конфигурация открыть копировать путь восстановить",
            Self::Application => "версия github лицензия",
            Self::Notices => "third party notices зависимости",
            Self::Reset(_) => "по умолчанию сбросить",
        }
    }
}

pub(super) fn settings(section: SettingsSection) -> &'static [Setting] {
    use Setting::{
        Application, ClearCache, ClearDownloads, ClearHistory, Config, Disk, DownloadsFolder,
        Field, Notices, Providers,
    };
    use SettingsField::*;

    match section {
        SettingsSection::Playback => &[
            Field(Player),
            Field(Quality),
            Field(Audio),
            Field(Subtitles),
            Field(PrefetchNextEpisode),
            Setting::Reset(SettingsSection::Playback),
        ],
        SettingsSection::Catalog => &[
            Field(CatalogEnabled),
            Providers,
            Setting::Reset(SettingsSection::Catalog),
        ],
        SettingsSection::Network => &[
            Field(TorrentsEnabled),
            Field(Download),
            Field(Upload),
            Field(MaxPeers),
            Field(Proxy),
            Setting::Reset(SettingsSection::Network),
        ],
        SettingsSection::Cache => &[
            Field(CacheLimit),
            Disk,
            Field(CacheFolder),
            ClearCache,
            DownloadsFolder,
            ClearDownloads,
            ClearHistory,
            Setting::Reset(SettingsSection::Cache),
        ],
        SettingsSection::About => &[Field(Theme), Application, Config, Notices],
    }
}

pub(super) fn matching(section: SettingsSection, query: &str) -> Vec<Setting> {
    fn normalized(text: &str) -> String {
        text.to_lowercase().replace('ё', "е")
    }
    let query = normalized(query);
    let section_title = normalized(section.title());
    settings(section)
        .iter()
        .copied()
        .filter(|setting| {
            let haystack = normalized(&format!(
                "{section_title} {} {}",
                setting.title(),
                setting.keywords(),
            ));
            query.split_whitespace().all(|word| haystack.contains(word))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn searches_multiple_words_across_section_and_setting_titles() {
        assert_eq!(
            matching(SettingsSection::Network, "СЕТЬ ПРоксИ"),
            [Setting::Field(SettingsField::Proxy)]
        );
        assert_eq!(
            matching(SettingsSection::Cache, "объем кЭша"),
            [Setting::Field(SettingsField::CacheLimit)]
        );
        assert!(matching(SettingsSection::Catalog, "Trakt ID").is_empty());
        assert_eq!(
            matching(SettingsSection::About, "  "),
            settings(SettingsSection::About)
        );
    }

    #[test]
    fn theme_is_the_first_application_setting_and_is_searchable() {
        let theme = Setting::Field(SettingsField::Theme);
        assert_eq!(settings(SettingsSection::About).first(), Some(&theme));
        assert_eq!(
            matching(SettingsSection::About, "приложение темная"),
            [theme]
        );
    }

    #[test]
    fn downloads_controls_are_searchable_in_cache_and_data() {
        assert_eq!(
            matching(SettingsSection::Cache, "папка загрузок"),
            [Setting::DownloadsFolder]
        );
        assert_eq!(
            matching(SettingsSection::Cache, "очистить скачанное"),
            [Setting::ClearDownloads]
        );
    }

    #[test]
    fn settings_units_round_trip_legacy_byte_counts() {
        for unit in [MIB, GIB] {
            for bytes in [1, 16_384, 10 * MIB + 3, u32::MAX.into(), i64::MAX as u64] {
                assert_eq!(parse_units(&format_units(bytes, unit), unit), Some(bytes));
            }
        }
        assert_eq!(parse_units("1,5", MIB), Some(MIB + MIB / 2));
        assert_eq!(parse_units(".5", GIB), Some(GIB / 2));
        assert_eq!(parse_units("0", MIB), Some(0));
        assert_eq!(parse_units("1e3", MIB), None);
        assert_eq!(parse_units("1.2,3", MIB), None);
        assert_eq!(parse_units("18446744073709551615", GIB), None);
    }

    #[test]
    fn validates_limits_before_emitting_changes() {
        assert!(EditField::Download.parse("0").is_err());
        assert!(EditField::Upload.parse("0,015625").is_ok());
        assert!(EditField::Download.parse("4096").is_err());
        assert!(EditField::CacheLimit.parse("0,0009").is_err());
        assert!(EditField::CacheLimit.parse("0,0009765625").is_ok());
        assert!(EditField::MaxPeers.parse("4096").is_ok());
        assert!(EditField::MaxPeers.parse("4097").is_err());
    }

    #[test]
    fn a_snapshot_preserves_unsaved_input_and_acknowledges_only_submitted_text() {
        let mut draft = Draft {
            baseline: "64".into(),
            submitted: Some("0128".into()),
        };
        assert!(!draft.synchronize("0128", "64".into()));
        assert!(draft.synchronize("0128", "128".into()));
        assert!(draft.submitted.is_none());

        draft.submitted = Some("256".into());
        assert!(!draft.synchronize("512", "256".into()));
        assert_eq!(draft.baseline, "256");
        assert!(draft.synchronize("256", "64".into()));
    }
}
