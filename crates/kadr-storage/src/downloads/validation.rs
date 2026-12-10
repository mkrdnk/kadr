use std::{collections::HashSet, path::Path};

use kadr_core::{
    catalog::{Media, MediaKind},
    source::ManualSource,
};
use url::Url;

use crate::{
    EpisodeKey, Error, MediaId, Result, SourceId, StoredSource, paths::validate_private_path,
};

use super::DownloadLocation;

const MAX_SNAPSHOT_BYTES: usize = 16 * 1024 * 1024;
const MAX_URL_BYTES: usize = 16 * 1024;

pub(super) fn owned_path(root: &Path, path: &Path) -> Result<()> {
    validate_private_path(root)?;
    validate_private_path(path)?;
    if path == root || !path.starts_with(root) {
        return Err(Error::InvalidInput("download location"));
    }
    Ok(())
}

pub(super) fn overlap(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

pub(super) fn download_location(location: &DownloadLocation) -> Result<DownloadLocation> {
    owned_path(&location.root, &location.work_dir)?;
    owned_path(&location.root, &location.output_path)?;
    if overlap(&location.work_dir, &location.output_path) {
        return Err(Error::InvalidInput("overlapping download paths"));
    }
    Ok(DownloadLocation {
        root: location.root.components().collect(),
        work_dir: location.work_dir.components().collect(),
        output_path: location.output_path.components().collect(),
    })
}

pub(super) fn release_labels(quality: Option<&str>, language: Option<&str>) -> Result<()> {
    for label in [quality, language].into_iter().flatten() {
        if label.trim().is_empty()
            || label.len() > 256
            || label.chars().any(char::is_control)
            || label.contains("://")
        {
            return Err(Error::InvalidInput("download release labels"));
        }
    }
    Ok(())
}

fn local_torrent_identity(id: &str) -> bool {
    id.rsplit_once(":file:").is_some_and(|(source, index)| {
        !source.starts_with("source:v1:http:")
            && source.parse::<kadr_core::source::SourceId>().is_ok()
            && index
                .parse::<usize>()
                .is_ok_and(|value| value.to_string() == index)
    })
}

pub(super) fn validate_local_source(
    id: &str,
    source: &StoredSource,
    source_id: &SourceId,
) -> Result<()> {
    if !id.starts_with("source:") {
        return Ok(());
    }
    let index = source
        .file_id()
        .ok_or(Error::InvalidInput("download torrent file"))?;
    if !matches!(
        source,
        StoredSource::TorrentLink { .. } | StoredSource::TorrentFile { .. }
    ) || id != format!("{}:file:{index}", source_id.as_str())
    {
        return Err(Error::InvalidInput("download source identity"));
    }
    Ok(())
}

pub(super) fn snapshot(media: &Media) -> Result<HashSet<EpisodeKey>> {
    let kind = match media.kind {
        MediaKind::Movie => "trakt:movie:",
        MediaKind::Series => "trakt:show:",
    };
    let catalog_id = media.id.strip_prefix(kind).is_some_and(|id| {
        !id.starts_with('0')
            && id.bytes().all(|byte| byte.is_ascii_digit())
            && id.parse::<u64>().is_ok_and(|id| id > 0)
    });
    let text_valid = |value: &str, limit: usize| value.len() <= limit && !value.contains('\0');
    if !(catalog_id || local_torrent_identity(&media.id))
        || media.title.trim().is_empty()
        || !text_valid(&media.title, 4096)
        || !text_valid(&media.description, 131_072)
        || !text_valid(&media.attribution, 4096)
        || media
            .original_title
            .as_deref()
            .is_some_and(|title| !text_valid(title, 4096))
        || media.year.is_some_and(|year| !(1..=9999).contains(&year))
        || media.rating_tenths.is_some_and(|rating| rating > 100)
        || media.episodes.len() > 20_000
        || (media.kind == MediaKind::Movie && !media.episodes.is_empty())
    {
        return Err(Error::InvalidInput("download media snapshot"));
    }
    for url in [
        media.poster_url.as_deref(),
        media.backdrop_url.as_deref(),
        Some(media.source_page.as_str()).filter(|page| !page.is_empty()),
    ]
    .into_iter()
    .flatten()
    {
        public_http_url(url)?;
    }

    let mut keys = HashSet::with_capacity(media.episodes.len());
    for episode in &media.episodes {
        let key = EpisodeKey::new(episode.season, episode.number)?;
        if !keys.insert(key)
            || !text_valid(&episode.title, 4096)
            || !text_valid(&episode.description, 65_536)
        {
            return Err(Error::InvalidInput("download episode snapshot"));
        }
        if let Some(url) = &episode.screenshot_url {
            public_http_url(url)?;
        }
    }
    Ok(keys)
}

pub(super) fn encode_snapshot(media: &Media) -> Result<Vec<u8>> {
    let payload =
        serde_json::to_vec(media).map_err(|_| Error::InvalidInput("download media snapshot"))?;
    if payload.len() > MAX_SNAPSHOT_BYTES {
        return Err(Error::InvalidInput("download media snapshot size"));
    }
    Ok(payload)
}

pub(super) fn decode_snapshot(id: &MediaId, bytes: &[u8]) -> Result<Media> {
    if bytes.len() > MAX_SNAPSHOT_BYTES {
        return Err(Error::CorruptData("download media snapshot size"));
    }
    let media: Media =
        serde_json::from_slice(bytes).map_err(|_| Error::CorruptData("download media snapshot"))?;
    if media.id != id.as_str() {
        return Err(Error::CorruptData("download media snapshot ID"));
    }
    snapshot(&media).map_err(|_| Error::CorruptData("download media snapshot"))?;
    Ok(media)
}

fn public_http_url(raw: &str) -> Result<Url> {
    if raw.len() > MAX_URL_BYTES || raw.contains('#') {
        return Err(Error::InvalidInput("download URL"));
    }
    let source = ManualSource::parse_link(raw).map_err(|_| Error::InvalidInput("download URL"))?;
    let url = source
        .http_url()
        .filter(|url| url.query().is_none())
        .ok_or(Error::InvalidInput("download URL"))?;
    Ok(url.clone())
}

/// The worker supplies a replayable direct HTTP video URL that requires no
/// credential material, an existing local torrent path, or a tracker descriptor.
/// Anonymous magnet identity survives sanitizing display names, web seeds and
/// arbitrary tracker URLs. Authenticated RuTracker uses its topic and hash.
pub(super) fn download_source(source: &StoredSource) -> Result<(StoredSource, SourceId)> {
    let durable = match source {
        StoredSource::Link(url) => StoredSource::Link(public_http_url(url)?.into()),
        StoredSource::TorrentLink { uri, file_id }
            if uri.len() <= MAX_URL_BYTES && file_id.is_some() =>
        {
            StoredSource::TorrentLink {
                uri: durable_magnet(uri)?,
                file_id: *file_id,
            }
        }
        StoredSource::TorrentFile {
            file_id: Some(_), ..
        }
        | StoredSource::RuTracker {
            file_id: Some(_), ..
        } => source.clone(),
        _ => return Err(Error::InvalidInput("download source selection")),
    };
    let id = durable.source_id()?;
    if source.source_id()? != id {
        return Err(Error::InvalidInput("download source identity"));
    }
    Ok((durable, id))
}

fn durable_magnet(raw: &str) -> Result<String> {
    let magnet = Url::parse(raw).map_err(|_| Error::InvalidInput("download magnet"))?;
    let mut pairs = Vec::new();
    let mut seen = HashSet::new();
    for (field, value) in magnet.query_pairs() {
        let pair = match field.as_ref() {
            "xt" => {
                let identity = value.to_ascii_lowercase();
                if !identity.starts_with("urn:btih:") && !identity.starts_with("urn:btmh:") {
                    continue;
                }
                ("xt", identity)
            }
            "tr" => {
                let Some(tracker) = public_announce_endpoint(&value) else {
                    continue;
                };
                ("tr", tracker.into())
            }
            _ => continue,
        };
        if seen.insert(pair.clone()) {
            pairs.push(pair);
        }
    }
    let mut durable = Url::parse("magnet:?").expect("valid empty magnet URL");
    durable.query_pairs_mut().extend_pairs(pairs);
    Ok(durable.into())
}

/// Keep only the public credential-free endpoints used by the existing Popcorn
/// replay policy. Engine still revalidates the source through provider policy.
fn public_announce_endpoint(raw: &str) -> Option<Url> {
    let url = Url::parse(raw).ok()?;
    if !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || url.query().is_some_and(|query| query != "magnet")
    {
        return None;
    }
    let allowed = (url.scheme() == "http"
        && url.port_or_known_default() == Some(80)
        && matches!(
            url.host_str(),
            Some("bt.t-ru.org" | "bt2.t-ru.org" | "bt3.t-ru.org" | "bt4.t-ru.org")
        )
        && url.path() == "/ann")
        || (url.scheme() == "udp"
            && url.host_str() == Some("opentor.net")
            && url.port() == Some(6969)
            && url.path().is_empty());
    allowed.then_some(url)
}
