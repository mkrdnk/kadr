use crate::{Language, RateLimit};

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

    pub(super) const fn remote_text_id(self) -> Option<&'static str> {
        Some(match self {
            Self::Audio => "settings_audio_language",
            Self::Download => "settings_download_limit",
            Self::Upload => "settings_upload_limit",
            Self::MaxPeers => "settings_max_peers",
            Self::CacheLimit => "settings_cache_limit",
            Self::Proxy => return None,
        })
    }

    pub(super) fn accepts_remote_text(self, value: &str) -> bool {
        match self {
            Self::Audio => {
                value.len() <= 35
                    && value
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
            }
            Self::MaxPeers => value.len() <= 4 && value.bytes().all(|byte| byte.is_ascii_digit()),
            Self::Download | Self::Upload | Self::CacheLimit => {
                value.len() <= 64
                    && value
                        .bytes()
                        .all(|byte| byte.is_ascii_digit() || matches!(byte, b',' | b'.'))
            }
            Self::Proxy => false,
        }
    }

    pub(super) const fn placeholder(self, language: Language) -> &'static str {
        match self {
            Self::Audio => language.text("Авто", "Auto"),
            Self::Download | Self::Upload => language.text("МиБ/с", "MiB/s"),
            Self::MaxPeers => language.text("От 1 до 4096", "1 to 4096"),
            Self::Proxy => language.text("Прямое соединение", "Direct connection"),
            Self::CacheLimit => language.text("ГиБ", "GiB"),
        }
    }

    pub(super) fn value(self, model: &SettingsModel) -> String {
        fn rate(limit: RateLimit, language: Language) -> String {
            match limit {
                RateLimit::Bps(bytes) => format_units(bytes, MIB, language),
                _ => String::new(),
            }
        }

        match self {
            Self::Audio => model.values.audio.clone().unwrap_or_default(),
            Self::Download => rate(model.values.download, model.values.language),
            Self::Upload => rate(model.values.upload, model.values.language),
            Self::MaxPeers => model.values.max_peers.to_string(),
            Self::Proxy => model.values.proxy.clone().unwrap_or_default(),
            Self::CacheLimit => match model.values.cache_limit {
                SettingsCacheLimit::Auto => String::new(),
                SettingsCacheLimit::Fixed(bytes) => format_units(bytes, GIB, model.values.language),
            },
        }
    }

    pub(super) fn parse(
        self,
        value: &str,
        language: Language,
    ) -> Result<SettingsChange, &'static str> {
        let value = value.trim();
        let optional = || (!value.is_empty()).then(|| value.to_owned());
        Ok(match self {
            Self::Audio => {
                if !value.is_empty() && !valid_language(value) {
                    return Err(language.text(
                        "Введите код языка, например ru, en или pt-BR.",
                        "Enter a language code, such as ru, en, or pt-BR.",
                    ));
                }
                SettingsChange::Audio(optional())
            }
            Self::Proxy => SettingsChange::Proxy(optional()),
            Self::Download | Self::Upload => {
                let bytes = parse_units(value, MIB)
                    .filter(|&bytes| (16_384..=u64::from(u32::MAX)).contains(&bytes))
                    .ok_or(language.text(
                        "Введите скорость от 0,015625 МиБ/с и меньше 4096 МиБ/с.",
                        "Enter a speed of at least 0.015625 MiB/s and below 4096 MiB/s.",
                    ))?;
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
                    .ok_or(language.text(
                        "Введите целое число от 1 до 4096.",
                        "Enter a whole number from 1 to 4096.",
                    ))?;
                SettingsChange::MaxPeers(peers)
            }
            Self::CacheLimit => {
                let bytes = parse_units(value, GIB)
                    .filter(|&bytes| (MIB..=i64::MAX as u64).contains(&bytes))
                    .ok_or(language.text(
                        "Введите объём в ГиБ. Минимальный размер — 1 МиБ (0,0009765625 ГиБ).",
                        "Enter a size in GiB. The minimum is 1 MiB (0.0009765625 GiB).",
                    ))?;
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
fn format_units(bytes: u64, unit: u64, language: Language) -> String {
    let mut formatted = (bytes / unit).to_string();
    let mut remaining = bytes % unit;
    if remaining != 0 {
        formatted.push_str(language.text(",", "."));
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

pub(super) fn disk_value(language: Language, bytes: Option<u64>) -> String {
    bytes.map_or_else(
        || language.text("Нет данных", "No data").into(),
        |bytes| {
            let hundredths = (u128::from(bytes) * 100 + u128::from(GIB / 2)) / u128::from(GIB);
            if bytes > 0 && hundredths == 0 {
                return language.text("< 0,01 ГиБ", "< 0.01 GiB").into();
            }
            crate::localized_format!(
                language,
                "{},{:02} ГиБ",
                "{}.{:02} GiB",
                hundredths / 100,
                hundredths % 100
            )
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
    RemotePairing,
    RemoteDevices,
    Reset(SettingsSection),
}

impl Setting {
    pub(super) const fn title(self, language: Language) -> &'static str {
        match self {
            Self::Field(field) => match field {
                SettingsField::Theme => language.text("Тема", "Theme"),
                SettingsField::Language => language.text("Язык интерфейса", "Interface language"),
                SettingsField::Player => language.text("Плеер по умолчанию", "Default player"),
                SettingsField::Quality => language.text("Качество видео", "Video quality"),
                SettingsField::Audio => language.text("Язык аудио", "Audio language"),
                SettingsField::Subtitles => language.text("Субтитры", "Subtitles"),
                SettingsField::PrefetchNextEpisode => {
                    language.text("Предзагрузка следующей серии", "Prefetch next episode")
                }
                SettingsField::CatalogEnabled => language.text("Внешний каталог", "Online catalog"),
                SettingsField::TorrentsEnabled => {
                    language.text("Обмен BitTorrent", "BitTorrent sharing")
                }
                SettingsField::Download => language.text("Лимит загрузки", "Download limit"),
                SettingsField::Upload => language.text("Лимит отдачи", "Upload limit"),
                SettingsField::MaxPeers => language.text("Максимум пиров", "Maximum peers"),
                SettingsField::Proxy => language.text("Прокси", "Proxy"),
                SettingsField::CacheLimit => language.text("Размер кэша", "Cache size"),
                SettingsField::CacheFolder => language.text("Папка кэша", "Cache folder"),
                SettingsField::RemoteEnabled => language.text("Доступ по сети", "Network access"),
                SettingsField::RemoteInterface => {
                    language.text("Сетевой интерфейс", "Network interface")
                }
            },
            Self::Providers => language.text("Поставщики данных", "Data providers"),
            Self::Disk => language.text("Место на диске", "Disk space"),
            Self::ClearCache => language.text("Очистка кэша", "Cache cleanup"),
            Self::DownloadsFolder => language.text("Папка скачанного", "Download folder"),
            Self::ClearDownloads => language.text("Скачанные видео", "Downloaded videos"),
            Self::ClearHistory => language.text("Очистка истории", "Watch history"),
            Self::Config => language.text("Файл настроек", "Settings file"),
            Self::Application => "Kadr",
            Self::Notices => {
                language.text("Лицензии сторонних компонентов", "Third-party licenses")
            }
            Self::RemotePairing => language.text("Подключение пульта", "Pair a remote"),
            Self::RemoteDevices => language.text("Связанные устройства", "Paired devices"),
            Self::Reset(_) => language.text("Сброс настроек раздела", "Reset section settings"),
        }
    }

    fn keywords(self, language: Language) -> &'static str {
        match self {
            Self::Field(field) => match field {
                SettingsField::Theme => language.text(
                    "оформление внешний вид системная светлая тёмная темная theme",
                    "appearance system light dark theme",
                ),
                SettingsField::Language => {
                    "язык интерфейса русский английский language Russian English"
                }
                SettingsField::Player => language.text("kadr mpv vlc плеер", "kadr mpv vlc player"),
                SettingsField::Quality => language.text(
                    "разрешение 720p 1080p 2160p 4k",
                    "resolution 720p 1080p 2160p 4k",
                ),
                SettingsField::Audio => {
                    language.text("звук озвучка дорожка", "sound audio track dub")
                }
                SettingsField::PrefetchNextEpisode => {
                    language.text("следующий эпизод буфер", "next episode buffer")
                }
                SettingsField::CatalogEnabled => language.text(
                    "trakt popcorn метаданные аккаунт история синхронизация",
                    "trakt popcorn metadata account history sync",
                ),
                SettingsField::TorrentsEnabled => {
                    language.text("торрент torrent согласие", "torrent sharing permission")
                }
                SettingsField::Download => {
                    language.text("скачивание скорость миБ", "downloading speed mib")
                }
                SettingsField::Upload => language.text(
                    "выгрузка скорость раздача миБ",
                    "uploading speed seeding mib",
                ),
                SettingsField::MaxPeers => {
                    language.text("лимит соединения участники", "limit connections peers")
                }
                SettingsField::Proxy => "proxy http https socks5",
                SettingsField::CacheLimit => language.text("лимит объём гиб", "limit size gib"),
                SettingsField::CacheFolder => {
                    language.text("каталог путь директория кеша", "path directory cache")
                }
                SettingsField::RemoteEnabled => language.text(
                    "управление телефон включить http локальная сеть",
                    "enable phone controller http local network",
                ),
                SettingsField::RemoteInterface => "Wi-Fi Ethernet IP",
                SettingsField::Subtitles => "",
            },
            Self::Providers => language.text(
                "trakt popcorn источники атрибуция",
                "trakt popcorn sources attribution",
            ),
            Self::Disk => language.text("занято свободно объём", "used free space size storage"),
            Self::ClearCache => language.text("очистить удалить кеш", "clear delete cache"),
            Self::DownloadsFolder => language.text(
                "каталог путь директория загрузок",
                "path directory downloads",
            ),
            Self::ClearDownloads => language.text(
                "очистить скачанное удалить загрузки",
                "clear delete downloads",
            ),
            Self::ClearHistory => {
                language.text("очистить удалить просмотры", "clear delete watch history")
            }
            Self::Config => language.text(
                "settings.toml конфигурация открыть копировать путь восстановить",
                "settings.toml configuration open copy path recover",
            ),
            Self::Application => language.text("версия github лицензия", "version github license"),
            Self::Notices => language.text(
                "third party notices зависимости",
                "third party notices dependencies",
            ),
            Self::RemotePairing => language.text("QR PIN адрес код", "QR PIN address code"),
            Self::RemoteDevices => language.text("отключить сеанс", "disconnect session"),
            Self::Reset(_) => language.text("по умолчанию сбросить", "restore defaults reset"),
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
        SettingsSection::Remote => &[
            Field(RemoteEnabled),
            Field(RemoteInterface),
            Setting::RemotePairing,
            Setting::RemoteDevices,
            Setting::Reset(SettingsSection::Remote),
        ],
        SettingsSection::About => &[Field(Theme), Field(Language), Application, Config, Notices],
    }
}

pub(super) fn matching(language: Language, section: SettingsSection, query: &str) -> Vec<Setting> {
    fn normalized(text: &str) -> String {
        text.to_lowercase().replace('ё', "е")
    }
    let query = normalized(query);
    let section_title = normalized(section.title(language));
    settings(section)
        .iter()
        .copied()
        .filter(|setting| {
            let haystack = normalized(&format!(
                "{section_title} {} {}",
                setting.title(language),
                setting.keywords(language),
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
            matching(Language::Russian, SettingsSection::Network, "СЕТЬ ПРоксИ"),
            [Setting::Field(SettingsField::Proxy)]
        );
        assert_eq!(
            matching(Language::Russian, SettingsSection::Cache, "объем кЭша"),
            [Setting::Field(SettingsField::CacheLimit)]
        );
        assert!(matching(Language::Russian, SettingsSection::Catalog, "Trakt ID").is_empty());
        assert_eq!(
            matching(Language::Russian, SettingsSection::About, "  "),
            settings(SettingsSection::About)
        );
    }

    #[test]
    fn theme_is_the_first_application_setting_and_is_searchable() {
        let theme = Setting::Field(SettingsField::Theme);
        assert_eq!(settings(SettingsSection::About).first(), Some(&theme));
        assert_eq!(
            matching(
                Language::Russian,
                SettingsSection::About,
                "приложение темная"
            ),
            [theme]
        );
    }

    #[test]
    fn interface_language_is_searchable_in_both_languages() {
        let field = Setting::Field(SettingsField::Language);
        assert_eq!(
            matching(Language::Russian, SettingsSection::About, "язык интерфейса"),
            [field]
        );
        assert_eq!(
            matching(
                Language::English,
                SettingsSection::About,
                "interface language"
            ),
            [field]
        );
    }

    #[test]
    fn downloads_controls_are_searchable_in_cache_and_data() {
        assert_eq!(
            matching(Language::Russian, SettingsSection::Cache, "папка загрузок"),
            [Setting::DownloadsFolder]
        );
        assert_eq!(
            matching(
                Language::Russian,
                SettingsSection::Cache,
                "очистить скачанное"
            ),
            [Setting::ClearDownloads]
        );
    }

    #[test]
    fn settings_units_round_trip_legacy_byte_counts() {
        for unit in [MIB, GIB] {
            for bytes in [1, 16_384, 10 * MIB + 3, u32::MAX.into(), i64::MAX as u64] {
                for language in [Language::Russian, Language::English] {
                    assert_eq!(
                        parse_units(&format_units(bytes, unit, language), unit),
                        Some(bytes)
                    );
                }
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
        assert!(EditField::Download.parse("0", Language::Russian).is_err());
        assert!(
            EditField::Upload
                .parse("0,015625", Language::Russian)
                .is_ok()
        );
        assert!(
            EditField::Download
                .parse("4096", Language::Russian)
                .is_err()
        );
        assert!(
            EditField::CacheLimit
                .parse("0,0009", Language::Russian)
                .is_err()
        );
        assert!(
            EditField::CacheLimit
                .parse("0,0009765625", Language::Russian)
                .is_ok()
        );
        assert!(EditField::MaxPeers.parse("4096", Language::Russian).is_ok());
        assert!(
            EditField::MaxPeers
                .parse("4097", Language::Russian)
                .is_err()
        );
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
