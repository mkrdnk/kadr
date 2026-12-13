//! Download queue and offline copies. The controller supplies display-ready snapshots.

use std::collections::BTreeMap;

use gpui::{FontWeight, SharedString};

use super::*;
use crate::{
    detail::{episode_count, season_label},
    screens::{bytes, measured_fraction, progress_track, transfer_progress},
};

/// An identifier assigned by the controller. It survives the transition from
/// job to completed copy and is independent of the current list order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DownloadId(i64);

impl DownloadId {
    pub fn new(value: i64) -> Self {
        Self(value)
    }

    pub fn as_i64(self) -> i64 {
        self.0
    }
}

/// One title per Trakt media ID. Preserve queue order within each state group.
/// Supply managed artwork separately through [KadrView::set_local_artwork].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DownloadsView {
    pub titles: Vec<DownloadTitle>,
    /// Verified managed bytes on available volumes.
    pub used_bytes: u64,
    /// Available bytes for the selected destination, if known.
    pub free_bytes: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum ActiveDownloadProgress {
    Determinate(f32),
    Indeterminate,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DownloadTitle {
    pub media: MediaCard,
    /// A target can have a completed copy and a pending replacement job.
    pub items: Vec<DownloadItem>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DownloadItem {
    pub id: DownloadId,
    /// The season and episode number. Films use `None`.
    pub episode: Option<(u16, u16)>,
    pub state: DownloadState,
    pub verified_bytes: u64,
    pub total_bytes: Option<u64>,
    pub quality: Option<String>,
    pub language: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DownloadState {
    Queued,
    Downloading,
    Paused,
    WaitingForDestination,
    /// Controller-sanitized display message.
    Failed(UiText),
    Ready,
    Missing,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DownloadAction {
    Refresh,
    Pause(DownloadId),
    Resume(DownloadId),
    Retry(DownloadId),
    Cancel(DownloadId),
    /// Play the validated local copy using the existing resume behavior.
    Play(DownloadId),
    /// Play the validated local copy from the beginning.
    PlayFromStart(DownloadId),
    /// Remove completed copies, including missing records. Pending jobs use Cancel.
    Remove(DownloadTarget),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DownloadTarget {
    Film(String),
    Episode {
        media_id: String,
        season: u16,
        episode: u16,
    },
    Season {
        media_id: String,
        season: u16,
    },
}

impl DownloadTarget {
    fn media_id(&self) -> &str {
        match self {
            Self::Film(id) => id,
            Self::Episode { media_id, .. } | Self::Season { media_id, .. } => media_id,
        }
    }

    fn matches_episode(&self, key: Option<(u16, u16)>) -> bool {
        match self {
            Self::Film(_) => key.is_none(),
            Self::Episode {
                season, episode, ..
            } => key == Some((*season, *episode)),
            Self::Season { season, .. } => key.is_some_and(|(number, _)| number == *season),
        }
    }

    fn label(&self, title: &str, language: Language) -> String {
        match self {
            Self::Film(_) => title.to_owned(),
            Self::Episode {
                season, episode, ..
            } => format!("{title} · S{season:02}E{episode:02}"),
            Self::Season { season, .. } => format!("{title} · {}", season_label(language, *season)),
        }
    }
}

impl DownloadState {
    pub(super) fn is_copy(&self) -> bool {
        matches!(self, Self::Ready | Self::Missing)
    }

    pub(super) fn status(&self, language: Language) -> &'static str {
        match self {
            Self::Queued => language.text("В очереди", "Queued"),
            Self::Downloading => language.text("Загружается", "Downloading"),
            Self::Paused => language.text("На паузе", "Paused"),
            Self::WaitingForDestination => {
                language.text("Ожидает подключения диска", "Waiting for drive")
            }
            Self::Failed(_) => language.text("Ошибка загрузки", "Download failed"),
            Self::Ready => language.text("Готово", "Ready"),
            Self::Missing => language.text("Файл недоступен", "File unavailable"),
        }
    }

    fn color(&self, palette: Palette) -> u32 {
        match self {
            Self::Ready | Self::Downloading => palette.accent,
            Self::Failed(_) => palette.error,
            Self::WaitingForDestination | Self::Missing => palette.warning,
            Self::Queued | Self::Paused => palette.muted,
        }
    }
}

impl DownloadItem {
    fn queue_action(&self) -> Option<DownloadAction> {
        match self.state {
            DownloadState::Queued
            | DownloadState::Downloading
            | DownloadState::WaitingForDestination => Some(DownloadAction::Pause(self.id)),
            DownloadState::Paused => Some(DownloadAction::Resume(self.id)),
            DownloadState::Failed(_) => Some(DownloadAction::Retry(self.id)),
            DownloadState::Ready | DownloadState::Missing => None,
        }
    }
}

impl DownloadsView {
    pub(super) fn title(&self, media_id: &str) -> Option<&DownloadTitle> {
        self.titles.iter().find(|title| title.media.id == media_id)
    }

    pub(super) fn active_progress(&self) -> Option<ActiveDownloadProgress> {
        let mut active = self
            .titles
            .iter()
            .flat_map(|title| &title.items)
            .filter(|item| item.state == DownloadState::Downloading)
            .peekable();
        active.peek()?;
        Some(
            match active.try_fold((0u128, 0u128), |(done, total), item| {
                let size = item.total_bytes.filter(|&size| size > 0)?;
                Some((
                    done + u128::from(item.verified_bytes.min(size)),
                    total + u128::from(size),
                ))
            }) {
                Some((done, total)) => {
                    ActiveDownloadProgress::Determinate((done as f64 / total as f64) as f32)
                }
                None => ActiveDownloadProgress::Indeterminate,
            },
        )
    }

    fn ordered_titles(&self) -> Vec<&DownloadTitle> {
        let mut titles: Vec<_> = self.titles.iter().collect();
        titles.sort_by_key(|title| {
            if title
                .items
                .iter()
                .any(|item| item.state == DownloadState::Downloading)
            {
                0
            } else if title.items.iter().any(|item| !item.state.is_copy()) {
                1
            } else {
                2
            }
        });
        titles
    }

    fn copies(&self, target: &DownloadTarget) -> impl Iterator<Item = &DownloadItem> {
        self.title(target.media_id())
            .into_iter()
            .flat_map(|title| &title.items)
            .filter(|item| item.state.is_copy() && target.matches_episode(item.episode))
    }

    pub(super) fn accepts(&self, action: &DownloadAction, can_play: bool) -> bool {
        let id = match action {
            DownloadAction::Refresh => return true,
            DownloadAction::Remove(target) => return self.copies(target).next().is_some(),
            DownloadAction::Pause(id)
            | DownloadAction::Resume(id)
            | DownloadAction::Retry(id)
            | DownloadAction::Cancel(id)
            | DownloadAction::Play(id)
            | DownloadAction::PlayFromStart(id) => *id,
        };
        self.titles
            .iter()
            .flat_map(|title| &title.items)
            .find(|item| item.id == id)
            .is_some_and(|item| match action {
                DownloadAction::Play(_) | DownloadAction::PlayFromStart(_) => {
                    can_play && item.state == DownloadState::Ready
                }
                DownloadAction::Cancel(_) => !item.state.is_copy(),
                _ => item.queue_action().as_ref() == Some(action),
            })
    }
}

#[derive(PartialEq, Eq)]
pub(super) struct DownloadRemoval {
    pub(super) target: DownloadTarget,
    ids: Vec<DownloadId>,
}

impl DownloadRemoval {
    pub(super) fn new(view: &DownloadsView, target: DownloadTarget) -> Option<Self> {
        let mut ids: Vec<_> = view.copies(&target).map(|item| item.id).collect();
        ids.sort_unstable();
        (!ids.is_empty()).then_some(Self { target, ids })
    }

    pub(super) fn matches(&self, view: &DownloadsView) -> bool {
        Self::new(view, self.target.clone()).as_ref() == Some(self)
    }
}

impl KadrView {
    /// Replace the managed download snapshot. Progress and action availability
    /// reflect acknowledged controller state.
    pub fn set_downloads(&mut self, downloads: DownloadsView, cx: &mut Context<Self>) {
        self.collapsed_download_seasons.retain(|(id, season)| {
            downloads.title(id).is_some_and(|title| {
                title
                    .items
                    .iter()
                    .any(|item| item.episode.is_some_and(|(number, _)| number == *season))
            })
        });
        self.model.downloads = Some(downloads);
        cx.notify();
    }

    /// Access the job and copy states for a Trakt card, including a replacement.
    pub fn download_title(&self, media_id: &str) -> Option<&DownloadTitle> {
        self.model.downloads.as_ref()?.title(media_id)
    }

    pub(super) fn ready_download(
        &self,
        media_id: &str,
        episode: Option<(u16, u16)>,
    ) -> Option<DownloadId> {
        self.download_title(media_id)?
            .items
            .iter()
            .find(|item| item.episode == episode && item.state == DownloadState::Ready)
            .map(|item| item.id)
    }

    pub(super) fn downloads_page(&self, cx: &mut Context<Self>) -> Div {
        let palette = self.palette;
        let mut content = column();
        let state = &self.model.states[Section::Transfers.index()];
        if !matches!(state, SectionState::Empty(_)) {
            content = content.child(self.state_card(Section::Transfers, cx));
        }
        let downloads = self.model.downloads.as_ref();
        if let Some(downloads) = downloads {
            let free = downloads.free_bytes.map_or_else(
                || self.language().text("нет данных", "unavailable").into(),
                |value| bytes(self.language(), value),
            );
            content = content.child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_x(px(20.))
                    .gap_y(px(4.))
                    .child(body(
                        palette,
                        crate::localized_format!(
                            self.language(),
                            "Скачано · {}",
                            "Downloaded · {}",
                            bytes(self.language(), downloads.used_bytes)
                        ),
                    ))
                    .child(body(
                        palette,
                        crate::localized_format!(
                            self.language(),
                            "Свободно на диске · {free}",
                            "Free disk space · {free}"
                        ),
                    )),
            );
            content = content.children(
                downloads
                    .ordered_titles()
                    .into_iter()
                    .map(|title| self.download_card(title, cx)),
            );
        }
        if matches!(state, SectionState::Empty(_))
            && downloads.is_none_or(|view| view.titles.is_empty())
        {
            content = content.child(
                tonal_panel(palette)
                    .child(section_heading(
                        self.language()
                            .text("Загрузок пока нет", "No downloads yet"),
                    ))
                    .child(body(
                        palette,
                        self.language().text(
                            "Загружайте фильмы и эпизоды из карточек, чтобы смотреть без сети.",
                            "Download movies and episodes from their title pages to watch offline.",
                        ),
                    )),
            );
        }
        utility_page(self.language(), Section::Transfers, content)
    }

    fn download_card(&self, title: &DownloadTitle, cx: &mut Context<Self>) -> Stateful<Div> {
        let palette = self.palette;
        let media = &title.media;
        let open = UiEvent::OpenDownloadedMedia(media.id.clone());
        let meta = match media.kind {
            MediaKind::Movie => self.language().text("Фильм", "Movie"),
            MediaKind::Series => self.language().text("Сериал", "TV show"),
        };
        let mut card = panel(palette)
            .id(SharedString::from(media.id.clone()))
            .child(
                self.poster_action(
                    ("download-card".into(), media.id.clone()),
                    Command::Emit(open.clone()),
                    self.accepts(&open),
                    cx,
                )
                .flex()
                .items_center()
                .gap(px(16.))
                .child(self.poster_image(&media.id, media.poster_url.as_deref(), media.kind, 76.))
                .child(
                    column()
                        .gap(px(5.))
                        .min_w_0()
                        .child(
                            div()
                                .truncate()
                                .text_size(px(17.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(media.title.clone()),
                        )
                        .child(body(
                            palette,
                            media
                                .year
                                .map_or_else(|| meta.to_owned(), |year| format!("{meta} · {year}")),
                        )),
                ),
            );

        let mut seasons: BTreeMap<u16, BTreeMap<u16, Vec<&DownloadItem>>> = BTreeMap::new();
        for item in &title.items {
            if let Some((season, number)) = item.episode {
                seasons
                    .entry(season)
                    .or_default()
                    .entry(number)
                    .or_default()
                    .push(item);
            } else {
                card = card.child(self.download_item(&media.id, item, cx));
            }
        }
        card.children(
            seasons
                .into_iter()
                .map(|(season, episodes)| self.download_season(media, season, episodes, cx)),
        )
    }

    fn download_season(
        &self,
        media: &MediaCard,
        season: u16,
        episodes: BTreeMap<u16, Vec<&DownloadItem>>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let palette = self.palette;
        let key = (media.id.clone(), season);
        let expanded = !self.collapsed_download_seasons.contains(&key);
        let ready = episodes
            .values()
            .filter(|items| items.iter().any(|item| item.state == DownloadState::Ready))
            .count();
        let missing = episodes
            .values()
            .filter(|items| {
                items
                    .iter()
                    .any(|item| item.state == DownloadState::Missing)
            })
            .count();
        let target = DownloadTarget::Season {
            media_id: media.id.clone(),
            season,
        };
        let mut summary = crate::localized_format!(
            self.language(),
            "{} · Готово {ready}",
            "{} · Ready {ready}",
            episode_count(self.language(), episodes.len())
        );
        if missing > 0 {
            summary.push_str(&crate::localized_format!(
                self.language(),
                " · Недоступно {missing}",
                " · Unavailable {missing}"
            ));
        }

        let jobs = episodes
            .values()
            .flatten()
            .filter(|item| !item.state.is_copy());
        let (job_count, verified, total) =
            jobs.fold((0, 0u64, Some(0u64)), |(count, done, total), item| {
                (
                    count + 1,
                    done.saturating_add(item.verified_bytes),
                    total
                        .zip(item.total_bytes)
                        .map(|(sum, size)| sum.saturating_add(size)),
                )
            });
        let progress = measured_fraction(Some(verified), total);
        div()
            .id(("download-season", u32::from(season)))
            .flex()
            .flex_col()
            .gap(px(8.))
            .border_t_1()
            .border_color(rgb(palette.border))
            .pt(px(8.))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        self.action(
                            (
                                ElementId::from(("toggle-season", u32::from(season))),
                                media.id.clone(),
                            ),
                            Command::ToggleDownloadSeason(key),
                            true,
                            cx,
                        )
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .px(px(6.))
                        .py(px(4.))
                        .child(if expanded { "▾" } else { "▸" })
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(season_label(self.language(), season)),
                        ),
                    )
                    .when(ready + missing > 0, |row| {
                        row.child(
                            self.download_remove_button(
                                (
                                    ElementId::from(("remove-season", u32::from(season))),
                                    media.id.clone(),
                                ),
                                self.language()
                                    .text("Удалить скачанное за сезон", "Delete season downloads"),
                                target,
                                cx,
                            ),
                        )
                    }),
            )
            .child(body(palette, summary))
            .when(job_count > 0, |section| {
                section
                    .child(body(
                        palette,
                        crate::localized_format!(
                            self.language(),
                            "Заданий · {job_count} · {}",
                            "Jobs · {job_count} · {}",
                            transfer_progress(self.language(), Some(verified), total)
                        ),
                    ))
                    .when_some(progress, |section, fraction| {
                        section.child(progress_track(palette, fraction))
                    })
            })
            .when(expanded, |section| {
                section.children(episodes.into_iter().map(|(number, items)| {
                    let name = media
                        .episodes
                        .iter()
                        .find(|row| row.season == season && row.number == number)
                        .map(|row| row.title.as_str())
                        .filter(|title| !title.is_empty());
                    let label = name.map_or_else(
                        || {
                            crate::localized_format!(
                                self.language(),
                                "Эпизод {number}",
                                "Episode {number}"
                            )
                        },
                        |title| format!("{number}. {title}"),
                    );
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .py(px(5.))
                        .child(
                            div()
                                .text_size(px(13.))
                                .font_weight(FontWeight::MEDIUM)
                                .child(label),
                        )
                        .children(
                            items
                                .into_iter()
                                .map(|item| self.download_item(&media.id, item, cx)),
                        )
                }))
            })
    }

    fn download_item(
        &self,
        media_id: &str,
        item: &DownloadItem,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let palette = self.palette;
        let state = &item.state;
        let progress = if state.is_copy() {
            item.total_bytes.map(|value| bytes(self.language(), value))
        } else {
            Some(transfer_progress(
                self.language(),
                Some(item.verified_bytes),
                item.total_bytes,
            ))
        };
        let fraction = (!state.is_copy())
            .then(|| measured_fraction(Some(item.verified_bytes), item.total_bytes))
            .flatten();
        let rendition = [item.quality.as_deref(), item.language.as_deref()]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" · ");

        div()
            .id(SharedString::from(format!(
                "download-item-{}",
                item.id.as_i64()
            )))
            .rounded(px(5.))
            .bg(rgb(palette.elevated))
            .px(px(10.))
            .py(px(7.))
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_x(px(12.))
                    .gap_y(px(4.))
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(rgb(state.color(palette)))
                            .child(state.status(self.language())),
                    )
                    .when_some(progress, |row, progress| row.child(body(palette, progress)))
                    .when(!rendition.is_empty(), |row| {
                        row.child(body(palette, rendition))
                    }),
            )
            .when_some(fraction, |row, fraction| {
                row.child(progress_track(palette, fraction))
            })
            .when_some(
                match state {
                    DownloadState::Failed(reason) => {
                        Some(reason.as_str(self.language())).filter(|reason| !reason.is_empty())
                    }
                    _ => None,
                },
                |row, reason| row.child(body(palette, reason)),
            )
            .child(self.download_item_actions(media_id, item, cx))
    }

    fn download_item_actions(
        &self,
        media_id: &str,
        item: &DownloadItem,
        cx: &mut Context<Self>,
    ) -> Div {
        let actions = div().flex().flex_wrap().gap(px(6.));
        let item_key = item.id.as_i64().cast_unsigned();
        if item.state.is_copy() {
            let target = match item.episode {
                None => DownloadTarget::Film(media_id.to_owned()),
                Some((season, episode)) => DownloadTarget::Episode {
                    media_id: media_id.to_owned(),
                    season,
                    episode,
                },
            };
            return actions
                .when(item.state == DownloadState::Ready, |row| {
                    row.child(self.download_button(
                        ("play-download", item_key),
                        self.language().text("Смотреть", "Watch"),
                        DownloadAction::Play(item.id),
                        true,
                        cx,
                    ))
                })
                .child(self.download_remove_button(
                    ("remove-copy", item_key),
                    self.language().text("Удалить", "Delete"),
                    target,
                    cx,
                ));
        }
        actions
            .when_some(item.queue_action(), |row, action| {
                let language = self.language();
                let label = match action {
                    DownloadAction::Pause(_) => language.text("Пауза", "Pause"),
                    DownloadAction::Resume(_) => language.text("Продолжить", "Resume"),
                    DownloadAction::Retry(_) => language.text("Повторить", "Retry"),
                    _ => unreachable!("queue action"),
                };
                row.child(self.download_button(
                    ("manage-download", item_key),
                    label,
                    action,
                    false,
                    cx,
                ))
            })
            .child(self.download_button(
                ("cancel-download", item_key),
                self.language().text("Отменить", "Cancel"),
                DownloadAction::Cancel(item.id),
                false,
                cx,
            ))
    }

    fn download_button(
        &self,
        id: impl Into<ElementId>,
        label: &'static str,
        action: DownloadAction,
        primary: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let event = UiEvent::Download(action);
        let enabled = self.accepts(&event);
        self.button(id, label, Command::Emit(event), primary, enabled, cx)
            .h(px(30.))
            .px(px(10.))
    }

    fn download_remove_button(
        &self,
        id: impl Into<ElementId>,
        label: &'static str,
        target: DownloadTarget,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        self.button(
            id,
            label,
            Command::AskRemoveDownload(target),
            false,
            true,
            cx,
        )
        .h(px(30.))
        .px(px(10.))
    }

    pub(super) fn download_removal_dialog(
        &self,
        removal: &DownloadRemoval,
        width: f32,
        height: f32,
        cx: &mut Context<Self>,
    ) -> Div {
        let palette = self.palette;
        let snapshot = self.model.downloads.as_ref();
        let title = self
            .download_title(removal.target.media_id())
            .map(|title| title.media.title.as_str());
        let valid = snapshot.is_some_and(|view| removal.matches(view));
        let content = div()
            .id("download-removal-content")
            .overflow_y_scroll()
            .px(px(20.))
            .pb(px(10.))
            .child(body(
                palette,
                self.language().text(
                    "Файлы будут удалены из загрузок. История просмотра сохранится.",
                    "The files will be deleted from Downloads. Your watch history will be kept.",
                ),
            ))
            .when(!valid, |body_element| {
                body_element.child(body(
                    palette,
                    self.language().text(
                        "Копии изменились. Закройте окно и повторите действие.",
                        "The copies changed. Close this dialog and try again.",
                    ),
                ))
            });
        modal::surface(
            palette,
            width,
            height,
            (460., 240.),
            column()
                .gap(px(4.))
                .p(px(20.))
                .child(section_heading(
                    self.language()
                        .text("Удалить скачанное?", "Delete downloaded files?"),
                ))
                .when_some(title, |header, title| {
                    header.child(body(palette, removal.target.label(title, self.language())))
                }),
            self.spatial_scroll(content),
            div()
                .flex()
                .justify_end()
                .gap(px(8.))
                .p(px(12.))
                .child(self.button(
                    "cancel-removal",
                    self.language().text("Отмена", "Cancel"),
                    Command::CloseOverlay,
                    false,
                    true,
                    cx,
                ))
                .child(self.button(
                    "confirm-removal",
                    self.language().text("Удалить", "Delete"),
                    Command::ConfirmRemoveDownload,
                    true,
                    valid,
                    cx,
                )),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SERIES: &str = "trakt:show:1";
    const FILM: &str = "trakt:movie:2";

    fn item(id: i64, episode: Option<(u16, u16)>, state: DownloadState) -> DownloadItem {
        DownloadItem {
            id: DownloadId::new(id),
            episode,
            state,
            verified_bytes: 4096,
            total_bytes: Some(8192),
            quality: Some("1080p".into()),
            language: None,
        }
    }

    fn snapshot() -> DownloadsView {
        let series = DownloadTitle {
            media: MediaCard {
                id: SERIES.into(),
                title: "Сериал".into(),
                kind: MediaKind::Series,
                ..MediaCard::default()
            },
            items: vec![
                item(1, Some((1, 1)), DownloadState::Ready),
                item(2, Some((1, 1)), DownloadState::Downloading),
                item(3, Some((1, 2)), DownloadState::Missing),
                item(4, Some((1, 3)), DownloadState::Paused),
                item(5, Some((1, 4)), DownloadState::WaitingForDestination),
                item(
                    6,
                    Some((1, 5)),
                    DownloadState::Failed("Ошибка чтения".into()),
                ),
            ],
        };
        let film = DownloadTitle {
            media: MediaCard {
                id: FILM.into(),
                title: "Фильм".into(),
                ..MediaCard::default()
            },
            items: vec![item(7, None, DownloadState::Ready)],
        };
        let pending = DownloadTitle {
            media: MediaCard {
                id: "trakt:movie:3".into(),
                title: "В очереди".into(),
                ..MediaCard::default()
            },
            items: vec![item(8, None, DownloadState::Queued)],
        };
        DownloadsView {
            titles: vec![film, pending, series],
            used_bytes: 32_768,
            free_bytes: None,
        }
    }

    #[test]
    fn sidebar_progress_counts_only_active_downloads_and_weights_them_by_size() {
        let mut view = snapshot();
        assert_eq!(
            view.active_progress(),
            Some(ActiveDownloadProgress::Determinate(0.5))
        );

        let next = &mut view.titles[1].items[0];
        next.state = DownloadState::Downloading;
        next.verified_bytes = 8192;
        next.total_bytes = Some(24_576);
        assert_eq!(
            view.active_progress(),
            Some(ActiveDownloadProgress::Determinate(0.375))
        );

        for size in [None, Some(0)] {
            view.titles[1].items[0].total_bytes = size;
            assert_eq!(
                view.active_progress(),
                Some(ActiveDownloadProgress::Indeterminate)
            );
        }

        view.titles[1].items[0].state = DownloadState::Queued;
        view.titles[2].items[1].state = DownloadState::Paused;
        assert_eq!(view.active_progress(), None);
    }

    #[test]
    fn orders_active_and_queued_cards_and_checks_each_job_against_current_state() {
        let view = snapshot();
        assert_eq!(
            view.ordered_titles()
                .into_iter()
                .map(|title| title.media.id.as_str())
                .collect::<Vec<_>>(),
            [SERIES, "trakt:movie:3", FILM],
        );
        let cases = [
            (1, true, false, false, false, false),
            (2, false, true, false, false, true),
            (3, false, false, false, false, false),
            (4, false, false, true, false, true),
            (5, false, true, false, false, true),
            (6, false, false, false, true, true),
            (7, true, false, false, false, false),
            (8, false, true, false, false, true),
            (9, false, false, false, false, false),
        ];
        for (id, play, pause, resume, retry, cancel) in cases {
            let id = DownloadId::new(id);
            for (action, enabled) in [
                (DownloadAction::Play(id), play),
                (DownloadAction::Pause(id), pause),
                (DownloadAction::Resume(id), resume),
                (DownloadAction::Retry(id), retry),
                (DownloadAction::Cancel(id), cancel),
            ] {
                assert_eq!(view.accepts(&action, true), enabled, "{action:?}");
            }
            assert!(!view.accepts(&DownloadAction::Play(id), false));
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn downloads_routes_open_offline_details_play_ready_targets_and_confirm_removal() {
        use std::{cell::RefCell, rc::Rc};

        gpui::Application::headless()
            .with_assets(IconAssets)
            .run(|cx| {
                let view = cx.new(|_| KadrView::new());
                let events = Rc::new(RefCell::new(Vec::new()));
                let _subscription = cx.subscribe(&view, {
                    let events = events.clone();
                    move |_, event, _| events.borrow_mut().push(event.clone())
                });
                let open = UiEvent::OpenDownloadedMedia(SERIES.into());
                let movie = UiEvent::Download(DownloadAction::Play(DownloadId::new(7)));
                let episode = UiEvent::Download(DownloadAction::Play(DownloadId::new(1)));
                let missing = UiEvent::Download(DownloadAction::Play(DownloadId::new(3)));
                let season = DownloadTarget::Season {
                    media_id: SERIES.into(),
                    season: 1,
                };

                view.update(cx, |view, cx| {
                    view.run_command(&Command::Navigate(Section::Transfers), cx);
                    assert_eq!(view.page(), Section::Transfers);
                    assert!(!view.catalog_enabled());
                    assert!(view.download_title(SERIES).is_none());
                    let _empty = view.downloads_page(cx);

                    view.set_downloads(snapshot(), cx);
                    let _partial = view.downloads_page(cx);
                    let key = (SERIES.to_owned(), 1);
                    view.run_command(&Command::ToggleDownloadSeason(key.clone()), cx);
                    assert!(view.collapsed_download_seasons.contains(&key));
                    view.run_command(&Command::ToggleDownloadSeason(key.clone()), cx);
                    assert!(!view.collapsed_download_seasons.contains(&key));

                    view.run_command(&Command::Emit(open.clone()), cx);
                    assert_eq!(view.detail_from, Section::Transfers);
                    assert_eq!(
                        view.loading_detail(view.navigation_revision()),
                        Some(SERIES)
                    );
                    view.set_detail_error("Карточка недоступна", cx);
                    view.run_command(&Command::RetryDetail, cx);
                    let detail = view.download_title(SERIES).unwrap().media.clone();
                    view.finish_detail(detail, cx);
                    assert!(view.detail_visible());
                    view.run_command(&Command::BackToResults, cx);
                    assert_eq!(view.page(), Section::Transfers);
                    assert!(!view.detail_visible());

                    view.run_command(&Command::Emit(movie.clone()), cx);
                    view.run_command(&Command::Emit(episode.clone()), cx);
                    view.run_command(&Command::Emit(missing), cx);

                    view.run_command(&Command::AskRemoveDownload(season.clone()), cx);
                    assert!(view.overlay(760., 560., 0., cx).is_some());
                    let mut changed = snapshot();
                    changed.titles[2].items[0].id = DownloadId::new(12);
                    view.set_downloads(changed, cx);
                    view.run_command(&Command::ConfirmRemoveDownload, cx);
                    assert!(view.download_removal.is_some());
                    view.run_command(&Command::CloseOverlay, cx);
                    view.run_command(&Command::AskRemoveDownload(season.clone()), cx);
                    view.run_command(&Command::ConfirmRemoveDownload, cx);
                    assert!(view.download_removal.is_none());
                });
                assert_eq!(
                    events.borrow().as_slice(),
                    [
                        UiEvent::Download(DownloadAction::Refresh),
                        open.clone(),
                        open,
                        UiEvent::CancelMoviePrefetch,
                        movie,
                        episode,
                        UiEvent::Download(DownloadAction::Remove(season)),
                    ]
                );
                cx.spawn(async |cx| cx.update(|cx| cx.quit()).unwrap())
                    .detach();
            });
    }
}
