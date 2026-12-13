use std::{fmt::Write as _, path::PathBuf};

use toml_edit::{DocumentMut, InlineTable, Item, Table, TableLike, Value, value};

use crate::{
    CacheLimit, Error, Language, PlayerChoice, PlayerPreference, RateLimit, Result,
    SubtitlePreference, ThemePreference, UserSettings,
    paths::{decode_path, encode_path},
};

pub(super) fn decode(document: &DocumentMut) -> Result<UserSettings> {
    let mut settings = UserSettings::default();
    let appearance = Section::from_document(document, "appearance")?;
    let playback = Section::from_document(document, "playback")?;
    let catalog = Section::from_document(document, "catalog")?;
    let network = Section::from_document(document, "network")?;
    let cache = Section::from_document(document, "cache")?;
    let downloads = Section::from_document(document, "downloads")?;
    let remote = Section::from_document(document, "remote")?;

    settings.theme = appearance.read("theme", settings.theme, |item| match item.as_str()? {
        "system" => Some(ThemePreference::System),
        "light" => Some(ThemePreference::Light),
        "dark" => Some(ThemePreference::Dark),
        _ => None,
    })?;
    settings.language = appearance.read("language", settings.language, |item| {
        match item.as_str()? {
            "ru" => Some(Language::Russian),
            "en" => Some(Language::English),
            _ => None,
        }
    })?;
    settings.default_player = playback.read("player", settings.default_player, parse_player)?;
    settings.preferred_resolution = playback.read("resolution", None, |item| {
        if item.as_str() == Some("auto") {
            Some(None)
        } else {
            Some(Some(parse_integer::<u16>(item)?))
        }
    })?;
    settings.preferred_language = playback.read("language", None, |item| {
        let language = item.as_str()?;
        Some((language != "auto").then(|| language.to_owned()))
    })?;
    settings.subtitles = playback.read("subtitles", settings.subtitles, |item| {
        match item.as_str()? {
            "player-default" => Some(SubtitlePreference::PlayerDefault),
            "off" => Some(SubtitlePreference::Off),
            _ => None,
        }
    })?;
    settings.prefetch_next_episode = playback.read(
        "prefetch_next_episode",
        settings.prefetch_next_episode,
        Item::as_bool,
    )?;
    settings.catalog_enabled = catalog.read("enabled", settings.catalog_enabled, Item::as_bool)?;
    settings.network.torrents_enabled = network.read(
        "torrents_enabled",
        settings.network.torrents_enabled,
        Item::as_bool,
    )?;
    settings.network.download = network.read("download", settings.network.download, parse_rate)?;
    settings.network.upload = network.read("upload", settings.network.upload, parse_rate)?;
    settings.network.max_connections = network.read(
        "max_connections",
        settings.network.max_connections,
        parse_integer,
    )?;
    settings.catalog_proxy = network.optional_string("catalog_proxy")?;
    settings.cache_limit = cache.read("limit", settings.cache_limit, |item| {
        if item.as_str() == Some("auto") {
            Some(CacheLimit::Auto)
        } else {
            Some(CacheLimit::Fixed(parse_integer(item)?))
        }
    })?;
    settings.cache_directory =
        cache.read("directory", None, |item| Some(Some(parse_path(item)?)))?;
    settings.downloads_directory =
        downloads.read("directory", None, |item| Some(Some(parse_path(item)?)))?;
    settings.remote_enabled = remote.read("enabled", settings.remote_enabled, Item::as_bool)?;
    settings.remote_interface = remote.optional_string("interface")?;

    settings.validate().map_err(|error| match error {
        Error::InvalidInput(field) => Error::InvalidSettingsFile(field),
        _ => error,
    })?;
    Ok(settings)
}

pub(super) fn encode(settings: &UserSettings) -> DocumentMut {
    let mut document = DocumentMut::new();
    let mut appearance = Table::new();
    appearance.insert(
        "theme",
        value(match settings.theme {
            ThemePreference::System => "system",
            ThemePreference::Light => "light",
            ThemePreference::Dark => "dark",
        }),
    );
    appearance.insert("language", value(settings.language.code()));
    document.insert("appearance", Item::Table(appearance));

    let mut playback = Table::new();
    playback.insert(
        "player",
        value(match settings.default_player {
            PlayerChoice::Auto => "auto",
            PlayerChoice::Explicit(PlayerPreference::Kadr) => "kadr",
            PlayerChoice::Explicit(PlayerPreference::Mpv) => "mpv",
            PlayerChoice::Explicit(PlayerPreference::Vlc) => "vlc",
        }),
    );
    playback.insert(
        "resolution",
        settings
            .preferred_resolution
            .map_or_else(|| value("auto"), |height| value(i64::from(height))),
    );
    playback.insert(
        "language",
        value(settings.preferred_language.as_deref().unwrap_or("auto")),
    );
    playback.insert(
        "subtitles",
        value(match settings.subtitles {
            SubtitlePreference::PlayerDefault => "player-default",
            SubtitlePreference::Off => "off",
        }),
    );
    playback.insert(
        "prefetch_next_episode",
        value(settings.prefetch_next_episode),
    );
    document.insert("playback", Item::Table(playback));

    let mut catalog = Table::new();
    catalog.insert("enabled", value(settings.catalog_enabled));
    document.insert("catalog", Item::Table(catalog));

    let mut network = Table::new();
    network.insert("torrents_enabled", value(settings.network.torrents_enabled));
    network.insert("download", encode_rate(settings.network.download));
    network.insert("upload", encode_rate(settings.network.upload));
    network.insert(
        "max_connections",
        value(i64::from(settings.network.max_connections)),
    );
    if let Some(proxy) = &settings.catalog_proxy {
        network.insert("catalog_proxy", value(proxy));
    }
    document.insert("network", Item::Table(network));

    let mut cache = Table::new();
    cache.insert(
        "limit",
        match settings.cache_limit {
            CacheLimit::Auto => value("auto"),
            CacheLimit::Fixed(bytes) => value(bytes as i64),
        },
    );
    if let Some(directory) = &settings.cache_directory {
        cache.insert("directory", path_item(directory));
    }
    document.insert("cache", Item::Table(cache));

    let mut downloads = Table::new();
    if let Some(directory) = &settings.downloads_directory {
        downloads.insert("directory", path_item(directory));
    }
    document.insert("downloads", Item::Table(downloads));

    let mut remote = Table::new();
    remote.insert("enabled", value(settings.remote_enabled));
    if let Some(interface) = &settings.remote_interface {
        remote.insert("interface", value(interface));
    }
    document.insert("remote", Item::Table(remote));

    document
}

fn path_item(directory: &std::path::Path) -> Item {
    if let Some(path) = directory.to_str() {
        return value(path);
    }
    let mut hex = String::new();
    for byte in encode_path(directory) {
        write!(hex, "{byte:02x}").expect("write to string");
    }
    let mut native = InlineTable::new();
    native.insert("native_hex", Value::from(hex));
    value(native)
}

struct Section<'a>(Option<&'a dyn TableLike>);

impl<'a> Section<'a> {
    fn from_document(document: &'a DocumentMut, name: &'static str) -> Result<Self> {
        let table = document
            .get(name)
            .map(|item| item.as_table_like().ok_or(Error::InvalidSettingsFile(name)))
            .transpose()?;
        Ok(Self(table))
    }

    fn read<T>(
        &self,
        key: &'static str,
        default: T,
        parse: impl FnOnce(&Item) -> Option<T>,
    ) -> Result<T> {
        match self.0.and_then(|table| table.get(key)) {
            Some(item) => parse(item).ok_or(Error::InvalidSettingsFile(key)),
            None => Ok(default),
        }
    }

    fn optional_string(&self, key: &'static str) -> Result<Option<String>> {
        self.read(key, None, |item| Some(Some(item.as_str()?.to_owned())))
    }
}

fn parse_integer<T: TryFrom<i64>>(item: &Item) -> Option<T> {
    item.as_integer()?.try_into().ok()
}

fn parse_player(item: &Item) -> Option<PlayerChoice> {
    Some(match item.as_str()? {
        "auto" => PlayerChoice::Auto,
        "kadr" | "browser" => PlayerChoice::Explicit(PlayerPreference::Kadr),
        "mpv" => PlayerChoice::Explicit(PlayerPreference::Mpv),
        "vlc" => PlayerChoice::Explicit(PlayerPreference::Vlc),
        _ => return None,
    })
}

fn parse_rate(item: &Item) -> Option<RateLimit> {
    match item.as_str() {
        Some("paused") => Some(RateLimit::Paused),
        Some("unlimited") => Some(RateLimit::Unlimited),
        _ => Some(RateLimit::BytesPerSecond(parse_integer(item)?)),
    }
}

fn encode_rate(rate: RateLimit) -> Item {
    match rate {
        RateLimit::Paused => value("paused"),
        RateLimit::Unlimited => value("unlimited"),
        RateLimit::BytesPerSecond(bytes) => value(bytes as i64),
    }
}

fn parse_path(item: &Item) -> Option<PathBuf> {
    if let Some(path) = item.as_str() {
        return Some(PathBuf::from(path));
    }
    let hex = item.as_table_like()?.get("native_hex")?.as_str()?;
    if !hex.len().is_multiple_of(2) || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let bytes = (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).ok())
        .collect::<Option<Vec<_>>>()?;
    decode_path(bytes).ok()
}
