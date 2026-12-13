//! Explicit download selection. Only the controller resolves and enqueues releases.
use std::collections::{BTreeMap, BTreeSet};

use super::{
    detail::{season_episodes, season_label},
    source_dialog::{public_label, source_metrics},
    *,
};

pub(super) struct DownloadDialog {
    media_id: String,
    title: String,
    season: Option<SeasonChoice>,
    request: Option<DownloadRequest>,
}

struct SeasonChoice {
    season: u16,
    whole: bool,
    checked: BTreeSet<u16>,
}

impl SeasonChoice {
    fn selection(&self) -> DownloadSelection {
        if self.whole {
            DownloadSelection::Season {
                season: self.season,
            }
        } else {
            DownloadSelection::Episodes(
                self.checked
                    .iter()
                    .map(|&number| DownloadEpisode {
                        season: self.season,
                        number,
                    })
                    .collect(),
            )
        }
    }

    fn can_search(&self) -> bool {
        self.whole || !self.checked.is_empty()
    }
}

struct DownloadRequest {
    id: u64,
    selection: DownloadSelection,
    stage: Stage,
    options: Option<DownloadSourceOptions>,
    choices: Choices,
    check_error: Option<String>,
}

enum Stage {
    Searching,
    SearchError(String),
    Choosing,
    Checking,
    Review(ReviewedDownload),
    Enqueueing(u64),
    EnqueueError(String),
}

pub(super) fn is_downloadable_title(media: &MediaCard) -> bool {
    let prefix = match media.kind {
        MediaKind::Movie => "trakt:movie:",
        MediaKind::Series => "trakt:show:",
    };
    media.id.strip_prefix(prefix).is_some_and(|id| {
        id.as_bytes()
            .first()
            .is_some_and(|first| matches!(first, b'1'..=b'9'))
            && id.parse::<u64>().is_ok()
    })
}

struct ReviewedDownload {
    result: DownloadSourceReview,
    replace: bool,
    updated: bool,
}

impl ReviewedDownload {
    fn can_confirm(&self) -> bool {
        !self.result.ready.is_empty() && (self.result.replacements.is_empty() || self.replace)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ReleaseTarget {
    Common,
    Individual(Option<DownloadEpisode>),
}

#[derive(Default)]
struct Choices {
    common: Option<usize>,
    individual: BTreeMap<Option<DownloadEpisode>, usize>,
}

impl Choices {
    fn selected(&self, target: ReleaseTarget) -> Option<usize> {
        match target {
            ReleaseTarget::Common => self.common,
            ReleaseTarget::Individual(episode) => self.individual.get(&episode).copied(),
        }
    }

    fn toggle(&mut self, target: ReleaseTarget, handle: usize) {
        let selected = self.selected(target) == Some(handle);
        match target {
            ReleaseTarget::Common => {
                self.individual.clear();
                self.common = (!selected).then_some(handle);
            }
            ReleaseTarget::Individual(episode) => {
                self.common = None;
                if selected {
                    self.individual.remove(&episode);
                } else {
                    self.individual.insert(episode, handle);
                }
            }
        }
    }

    fn handles(&self) -> Vec<usize> {
        match self.common {
            Some(handle) => vec![handle],
            None => self.individual.values().copied().collect(),
        }
    }

    fn is_empty(&self) -> bool {
        self.common.is_none() && self.individual.is_empty()
    }
}

impl DownloadRequest {
    fn choose(&mut self, target: ReleaseTarget, handle: usize) {
        let Some(options) = self.options.as_ref() else {
            return;
        };
        let rows = match target {
            ReleaseTarget::Common => Some(&options.common),
            ReleaseTarget::Individual(episode) => options
                .targets
                .iter()
                .find(|target| target.episode == episode)
                .map(|target| &target.sources),
        };
        if rows.is_some_and(|rows| rows.iter().any(|row| row.index == handle)) {
            self.choices.toggle(target, handle);
            self.check_error = None;
        }
    }
}

#[derive(Clone)]
pub(super) enum DownloadDialogCommand {
    Open,
    WholeSeason(bool),
    ToggleEpisode(u16),
    FindEpisodes,
    Request(u64, RequestCommand),
}

#[derive(Clone, Copy)]
pub(super) enum RequestCommand {
    Choose(ReleaseTarget, usize),
    BackToEpisodes,
    Check,
    BackToReleases,
    ToggleReplacement(u64),
    Confirm(u64),
    Retry,
}

impl KadrView {
    /// Apply a current discovery snapshot. The controller checks its discovery stamp.
    pub fn set_download_source_options(
        &mut self,
        request: u64,
        state: DownloadSourceState<DownloadSourceOptions>,
        cx: &mut Context<Self>,
    ) {
        let Some(active) = self.download_request_mut(request) else {
            return;
        };
        if !matches!(active.stage, Stage::Searching) {
            return;
        }
        match state {
            DownloadSourceState::Loading => return,
            DownloadSourceState::Ready(options) => {
                active.options = Some(options);
                active.stage = Stage::Choosing;
            }
            DownloadSourceState::Error(message) => active.stage = Stage::SearchError(message),
        }
        cx.notify();
    }

    /// Apply the validation result for the currently submitted selection.
    pub fn set_download_source_review(
        &mut self,
        request: u64,
        state: DownloadSourceState<DownloadSourceReview>,
        cx: &mut Context<Self>,
    ) {
        let Some(active) = self.download_request_mut(request) else {
            return;
        };
        match (&active.stage, state) {
            (Stage::Checking, DownloadSourceState::Ready(result)) => {
                active.stage = Stage::Review(ReviewedDownload {
                    result,
                    replace: false,
                    updated: false,
                });
            }
            (Stage::Enqueueing(confirmed), DownloadSourceState::Ready(result))
                if *confirmed != result.confirmation =>
            {
                active.stage = Stage::Review(ReviewedDownload {
                    result,
                    replace: false,
                    updated: true,
                });
            }
            (Stage::Checking, DownloadSourceState::Error(message)) => {
                active.check_error = Some(message);
                active.stage = Stage::Choosing;
            }
            _ => return,
        }
        cx.notify();
    }

    /// Acknowledge enqueueing after the user confirmed the exact review.
    pub fn set_download_enqueue_result(
        &mut self,
        request: u64,
        result: Result<Vec<DownloadId>, String>,
        cx: &mut Context<Self>,
    ) {
        let Some(active) = self.download_request_mut(request) else {
            return;
        };
        if !matches!(active.stage, Stage::Enqueueing(_)) {
            return;
        }
        match result {
            Ok(_) => {
                self.download_dialog = None;
                self.set_status(
                    UiStatus::info(crate::UiText::localized(
                        "Добавлено в загрузки",
                        "Added to downloads",
                    )),
                    cx,
                );
            }
            Err(message) => {
                active.stage = Stage::EnqueueError(message);
                cx.notify();
            }
        }
    }

    /// Close the managed source picker and cancel its discovery request.
    pub fn dismiss_download_dialog(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(dialog) = self.download_dialog.take() else {
            return false;
        };
        if let Some(request) = dialog.request {
            cx.emit(UiEvent::CancelDownloadSources {
                request: request.id,
            });
        }
        cx.notify();
        true
    }

    pub(super) fn download_would_replace_copy(&self) -> bool {
        self.download_dialog.as_ref().and_then(|dialog| dialog.request.as_ref())
            .is_some_and(|request| matches!(&request.stage, Stage::Review(review) if !review.result.replacements.is_empty()))
    }

    fn download_request_mut(&mut self, id: u64) -> Option<&mut DownloadRequest> {
        self.download_dialog
            .as_mut()?
            .request
            .as_mut()
            .filter(|request| request.id == id)
    }

    pub(super) fn can_open_download_dialog(&self, media: &MediaCard) -> bool {
        is_downloadable_title(media)
            && self.detail_visible()
            && !self.model.movie_watch_pending
            && self.download_removal.is_none()
            && (media.kind == MediaKind::Movie || self.current_detail_season(media).is_some())
    }

    pub(super) fn run_download_dialog_command(
        &mut self,
        command: &DownloadDialogCommand,
        cx: &mut Context<Self>,
    ) {
        use DownloadDialogCommand::*;
        if matches!(command, Open) {
            let Some(media) = self
                .model
                .media
                .as_ref()
                .filter(|media| self.can_open_download_dialog(media))
            else {
                return;
            };
            let season = (media.kind == MediaKind::Series)
                .then(|| self.current_detail_season(media))
                .flatten()
                .map(|season| SeasonChoice {
                    season,
                    whole: true,
                    checked: BTreeSet::new(),
                });
            let film = media.kind == MediaKind::Movie;
            self.download_dialog = Some(DownloadDialog {
                title: media.title.clone(),
                media_id: media.id.clone(),
                season,
                request: None,
            });
            if film {
                self.find_download_sources(DownloadSelection::Film, cx);
            }
        } else if let Request(id, command) = command {
            self.run_download_request_command(*id, *command, cx);
        } else {
            let Some(season) = self
                .download_dialog
                .as_mut()
                .filter(|dialog| dialog.request.is_none())
                .and_then(|dialog| dialog.season.as_mut())
            else {
                return;
            };
            match *command {
                WholeSeason(whole) => season.whole = whole,
                ToggleEpisode(number)
                    if !season.whole
                        && self.model.media.as_ref().is_some_and(|media| {
                            media.episodes.iter().any(|episode| {
                                episode.season == season.season && episode.number == number
                            })
                        }) =>
                {
                    if !season.checked.remove(&number) {
                        season.checked.insert(number);
                    }
                }
                FindEpisodes if season.can_search() => {
                    let selection = season.selection();
                    self.find_download_sources(selection, cx);
                }
                _ => return,
            }
        }
        cx.notify();
    }

    fn run_download_request_command(
        &mut self,
        id: u64,
        command: RequestCommand,
        cx: &mut Context<Self>,
    ) {
        use RequestCommand::*;
        let Some(active) = self.download_request_mut(id) else {
            return;
        };
        match (&mut active.stage, command) {
            (Stage::Choosing, Choose(target, handle)) => active.choose(target, handle),
            (Stage::Choosing, Check) if !active.choices.is_empty() => {
                active.check_error = None;
                active.stage = Stage::Checking;
                cx.emit(UiEvent::PrepareDownload {
                    request: id,
                    choices: active.choices.handles(),
                });
            }
            (Stage::Review(_), BackToReleases) => active.stage = Stage::Choosing,
            (Stage::Review(review), ToggleReplacement(confirmation))
                if review.result.confirmation == confirmation
                    && !review.result.replacements.is_empty()
                    && !review.result.ready.is_empty() =>
            {
                review.replace = !review.replace;
            }
            (Stage::Review(review), Confirm(confirmation))
                if review.result.confirmation == confirmation && review.can_confirm() =>
            {
                active.stage = Stage::Enqueueing(confirmation);
                cx.emit(UiEvent::ConfirmDownload {
                    request: id,
                    confirmation,
                });
            }
            (Stage::SearchError(_) | Stage::EnqueueError(_), Retry) => {
                let selection = active.selection.clone();
                self.find_download_sources(selection, cx);
            }
            (
                Stage::Searching | Stage::SearchError(_) | Stage::Choosing | Stage::EnqueueError(_),
                BackToEpisodes,
            ) => {
                if let Some(dialog) = &mut self.download_dialog
                    && dialog.season.is_some()
                {
                    dialog.request = None;
                    cx.emit(UiEvent::CancelDownloadSources { request: id });
                }
            }
            _ => {}
        }
    }

    fn find_download_sources(&mut self, selection: DownloadSelection, cx: &mut Context<Self>) {
        let Some(dialog) = self.download_dialog.as_mut() else {
            return;
        };
        if let Some(previous) = dialog.request.take() {
            cx.emit(UiEvent::CancelDownloadSources {
                request: previous.id,
            });
        }
        self.download_request_sequence += 1;
        let request = self.download_request_sequence;
        dialog.request = Some(DownloadRequest {
            id: request,
            selection: selection.clone(),
            stage: Stage::Searching,
            options: None,
            choices: Choices::default(),
            check_error: None,
        });
        cx.emit(UiEvent::FindDownloadSources {
            request,
            media_id: dialog.media_id.clone(),
            selection,
        });
    }

    pub(super) fn download_source_dialog(
        &self,
        dialog: &DownloadDialog,
        width: f32,
        height: f32,
        cx: &mut Context<Self>,
    ) -> Div {
        let (heading, content, footer) = if let Some(request) = &dialog.request {
            self.download_request_content(dialog, request, cx)
        } else if let Some(season) = &dialog.season {
            (
                self.language()
                    .text("Эпизоды для загрузки", "Episodes to download"),
                self.download_episode_choices(season, cx),
                self.source_footer().justify_end().child(self.button(
                    "download-find",
                    self.language().text("Найти раздачи", "Find releases"),
                    Command::DownloadDialog(DownloadDialogCommand::FindEpisodes),
                    true,
                    season.can_search(),
                    cx,
                )),
            )
        } else {
            return div();
        };
        modal::surface(
            self.palette,
            width,
            height,
            (740., 650.),
            self.source_header(None, heading, Some(&dialog.title), cx),
            self.spatial_scroll(content),
            footer,
        )
    }

    fn download_episode_choices(
        &self,
        choice: &SeasonChoice,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        use DownloadDialogCommand::*;
        let episodes = self.model.media.as_ref().map_or_else(Vec::new, |media| {
            season_episodes(&media.episodes, Some(choice.season))
        });
        download_dialog_body("download-episode-choices")
            .child(div().text_size(px(15.)).child(season_label(self.language(), choice.season)))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(self.choice(
                        "download-whole-season",
                        self.language().text("Весь сезон", "Entire season"),
                        Command::DownloadDialog(WholeSeason(true)),
                        choice.whole,
                        true,
                        cx,
                    ))
                    .child(self.choice(
                        "download-individual-episodes",
                        self.language().text("Отдельные эпизоды", "Individual episodes"),
                        Command::DownloadDialog(WholeSeason(false)),
                        !choice.whole,
                        true,
                        cx,
                    )),
            )
            .when(choice.whole, |content| {
                content.child(body(
                    self.palette,
                    self.language().text("Проверим, какие эпизоды сезона уже вышли и доступны для загрузки.", "We’ll check which episodes of the season have aired and are available to download."),
                ))
            })
            .when(!choice.whole, |content| {
                content.children(episodes.into_iter().map(|episode| {
                    self.download_checkbox(
                        ("download-episode", usize::from(episode.number)),
                        episode_title(self.language(), episode),
                        Command::DownloadDialog(ToggleEpisode(episode.number)),
                        choice.checked.contains(&episode.number),
                        cx,
                    )
                }))
            })
    }

    fn download_request_content(
        &self,
        dialog: &DownloadDialog,
        request: &DownloadRequest,
        cx: &mut Context<Self>,
    ) -> (&'static str, Stateful<Div>, Div) {
        use RequestCommand::*;
        let event =
            |command| Command::DownloadDialog(DownloadDialogCommand::Request(request.id, command));
        let mut footer = self.source_footer();
        if dialog.season.is_some()
            && matches!(
                request.stage,
                Stage::Searching | Stage::SearchError(_) | Stage::Choosing | Stage::EnqueueError(_)
            )
        {
            footer = footer.child(self.button(
                "download-back-to-episodes",
                self.language().text("К эпизодам", "Back to episodes"),
                event(BackToEpisodes),
                false,
                true,
                cx,
            ));
        }
        match &request.stage {
            Stage::Searching => (
                self.language()
                    .text("Раздачи для загрузки", "Releases for download"),
                self.download_message(
                    self.language().text("Ищем раздачи…", "Finding releases…"),
                    false,
                ),
                footer,
            ),
            Stage::SearchError(message) | Stage::EnqueueError(message) => (
                self.language().text("Загрузка", "Download"),
                self.download_message(message, true),
                footer.child(
                    self.button(
                        "download-retry",
                        self.language()
                            .text("Найти раздачи снова", "Find releases again"),
                        event(Retry),
                        true,
                        true,
                        cx,
                    ),
                ),
            ),
            Stage::Choosing => (
                self.language()
                    .text("Раздачи для загрузки", "Releases for download"),
                self.download_release_choices(request, cx),
                footer.child(
                    self.button(
                        "download-check",
                        self.language()
                            .text("Проверить выбранное", "Check selection"),
                        event(Check),
                        true,
                        !request.choices.is_empty(),
                        cx,
                    ),
                ),
            ),
            Stage::Checking => (
                self.language()
                    .text("Проверка загрузки", "Checking download"),
                self.download_message(
                    self.language().text(
                        "Проверяем файлы в выбранных раздачах…",
                        "Checking files in the selected releases…",
                    ),
                    false,
                ),
                footer,
            ),
            Stage::Review(review) => (
                self.language()
                    .text("Подтверждение загрузки", "Confirm download"),
                self.download_review(request, review, cx),
                footer
                    .child(self.button(
                        "download-back-to-releases",
                        self.language().text("К раздачам", "Back to releases"),
                        event(BackToReleases),
                        false,
                        true,
                        cx,
                    ))
                    .child(self.button(
                        "download-confirm",
                        if review.result.replacements.is_empty() {
                            self.language()
                                .text("Добавить в загрузки", "Add to downloads")
                        } else {
                            self.language().text(
                                "Подтвердить замену и загрузку",
                                "Confirm replacement and download",
                            )
                        },
                        event(Confirm(review.result.confirmation)),
                        true,
                        review.can_confirm(),
                        cx,
                    )),
            ),
            Stage::Enqueueing(_) => (
                self.language()
                    .text("Подтверждение загрузки", "Confirm download"),
                self.download_message(
                    self.language()
                        .text("Добавляем в загрузки…", "Adding to downloads…"),
                    false,
                ),
                footer,
            ),
        }
    }

    fn download_message(&self, message: &str, error: bool) -> Stateful<Div> {
        download_dialog_body("download-message").child(
            body(self.palette, public_label(self.language(), message))
                .when(error, |line| line.text_color(rgb(self.palette.error))),
        )
    }

    fn download_release_choices(
        &self,
        request: &DownloadRequest,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let mut content = download_dialog_body("download-release-choices");
        let Some(options) = request.options.as_ref() else {
            return content;
        };
        if let Some(error) = &request.check_error {
            content = content.child(
                body(self.palette, public_label(self.language(), error))
                    .text_color(rgb(self.palette.error)),
            );
        }
        content = content.children(
            options
                .issues
                .iter()
                .map(|issue| self.download_issue(issue)),
        );
        if options.common.is_empty() && options.targets.is_empty() {
            return content.child(body(
                self.palette,
                self.language().text(
                    "Нет раздач для выбранной загрузки.",
                    "No releases available for this download.",
                ),
            ));
        }
        if !options.common.is_empty() {
            let heading = if matches!(request.selection, DownloadSelection::Film) {
                self.language().text("Раздачи фильма", "Movie releases")
            } else {
                self.language().text(
                    "Одна раздача для доступных эпизодов",
                    "One release for all available episodes",
                )
            };
            content =
                content
                    .child(div().text_size(px(15.)).child(heading))
                    .children(options.common.iter().map(|row| {
                        self.download_release_row(request, ReleaseTarget::Common, row, cx)
                    }));
        }
        for target in &options.targets {
            if target.sources.is_empty() {
                if !options
                    .issues
                    .iter()
                    .any(|issue| issue.episode == target.episode)
                {
                    content = content.child(body(
                        self.palette,
                        crate::localized_format!(
                            self.language(),
                            "{} · нет раздач",
                            "{} · no releases",
                            target_label(self.language(), target.episode)
                        ),
                    ));
                }
                continue;
            }
            content = content
                .child(
                    div()
                        .text_size(px(15.))
                        .child(target_label(self.language(), target.episode)),
                )
                .children(target.sources.iter().map(|row| {
                    self.download_release_row(
                        request,
                        ReleaseTarget::Individual(target.episode),
                        row,
                        cx,
                    )
                }));
        }
        content
    }

    fn download_release_row(
        &self,
        request: &DownloadRequest,
        target: ReleaseTarget,
        row: &SourceRow,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let palette = self.palette;
        let selected = request.choices.selected(target) == Some(row.index);
        self.action(
            (
                match target {
                    ReleaseTarget::Common => "download-common-release",
                    ReleaseTarget::Individual(_) => "download-individual-release",
                },
                row.index,
            ),
            Command::DownloadDialog(DownloadDialogCommand::Request(
                request.id,
                RequestCommand::Choose(target, row.index),
            )),
            true,
            cx,
        )
        .flex()
        .items_center()
        .gap_3()
        .p_2()
        .bg(rgb(if selected {
            palette.selected
        } else {
            palette.panel
        }))
        .hover(move |style| {
            style.bg(rgb(if selected {
                palette.selected_hover
            } else {
                palette.hover
            }))
        })
        .child(selection_mark(palette, selected))
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .gap_1()
                .min_w_0()
                .when(!row.title.is_empty(), |details| {
                    details.child(div().child(public_label(self.language(), &row.title)))
                })
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_x_3()
                        .gap_y_1()
                        .children(source_metrics(self.language(), row, palette)),
                ),
        )
    }

    fn download_review(
        &self,
        request: &DownloadRequest,
        checked: &ReviewedDownload,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let palette = self.palette;
        let review = &checked.result;
        let mut content =
            download_dialog_body("download-review").when(checked.updated, |content| {
                content.child(body(
                    palette,
                    self.language().text(
                        "Очередь изменилась. Проверьте обновлённый список.",
                        "The queue changed. Review the updated list.",
                    ),
                ))
            });
        if review.ready.is_empty() {
            content = content.child(body(
                palette,
                self.language().text(
                    "Нет файлов, которые можно добавить в загрузки.",
                    "No files are available to add to downloads.",
                ),
            ));
        } else {
            content = content
                .child(
                    div().text_size(px(15.)).child(
                        self.language()
                            .text("Можно добавить в загрузки", "Available to download"),
                    ),
                )
                .child(body(palette, target_labels(self.language(), &review.ready)));
        }
        if let Some(options) = &request.options {
            content = content.children(
                options
                    .issues
                    .iter()
                    .filter(|issue| !review.issues.contains(issue))
                    .map(|issue| self.download_issue(issue)),
            );
            let skipped: Vec<_> = options
                .targets
                .iter()
                .map(|target| target.episode)
                .filter(|episode| {
                    !review.ready.contains(episode)
                        && !options
                            .issues
                            .iter()
                            .chain(&review.issues)
                            .any(|issue| issue.episode == *episode)
                })
                .collect();
            if !skipped.is_empty() {
                content = content.child(body(
                    palette,
                    crate::localized_format!(
                        self.language(),
                        "Без загрузки · {}",
                        "Skipped · {}",
                        target_labels(self.language(), &skipped)
                    ),
                ));
            }
        }
        content = content.children(review.issues.iter().map(|issue| self.download_issue(issue)));
        if !review.replacements.is_empty() {
            content =
                content.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .rounded_md()
                        .p_3()
                        .bg(rgb(palette.panel))
                        .child(div().text_color(rgb(palette.warning)).child(
                            crate::localized_format!(
                                self.language(),
                                "Замена скачанных копий · {}",
                                "Replacing downloaded copies · {}",
                                target_labels(self.language(), &review.replacements)
                            ),
                        ))
                        .child(body(
                            palette,
                            self.language().text(
                                "Готовые копии можно смотреть до завершения новых загрузок.",
                                "You can watch existing copies until the new downloads finish.",
                            ),
                        ))
                        .when(!review.ready.is_empty(), |panel| {
                            panel.child(self.download_checkbox(
                                "download-replace-checkbox",
                                self.language().text(
                                    "Подтверждаю замену скачанных копий",
                                    "Replace existing downloaded copies",
                                ),
                                Command::DownloadDialog(DownloadDialogCommand::Request(
                                    request.id,
                                    RequestCommand::ToggleReplacement(review.confirmation),
                                )),
                                checked.replace,
                                cx,
                            ))
                        }),
                );
        }
        content
    }

    fn download_issue(&self, issue: &DownloadSourceIssue) -> Div {
        let message = public_label(self.language(), &issue.message);
        let text = match issue.episode {
            Some(episode) => format!(
                "{} · {message}",
                target_label(self.language(), Some(episode))
            ),
            None => message,
        };
        body(self.palette, text).text_color(rgb(self.palette.warning))
    }

    fn download_checkbox(
        &self,
        id: impl Into<ElementId>,
        label: impl Into<String>,
        command: Command,
        checked: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let palette = self.palette;
        self.action(id, command, true, cx)
            .flex()
            .items_center()
            .gap_3()
            .p_2()
            .when(checked, |row| row.bg(rgb(palette.selected)))
            .hover(move |style| {
                style.bg(rgb(if checked {
                    palette.selected_hover
                } else {
                    palette.hover
                }))
            })
            .child(selection_mark(palette, checked))
            .child(div().flex_1().min_w_0().child(label.into()))
    }
}

fn download_dialog_body(id: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .overflow_y_scroll()
        .px(px(20.))
        .pt(px(6.))
        .pb(px(20.))
        .flex()
        .flex_col()
        .gap_2()
}

fn selection_mark(palette: Palette, checked: bool) -> Div {
    div()
        .size(px(16.))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .border_1()
        .border_color(rgb(if checked {
            palette.accent
        } else {
            palette.muted
        }))
        .rounded_sm()
        .when(checked, |mark| {
            mark.child(icon("check", 12., palette.accent))
        })
}

fn episode_title(language: Language, episode: &EpisodeRow) -> String {
    if episode.title.trim().is_empty() {
        crate::localized_format!(language, "Эпизод {}", "Episode {}", episode.number)
    } else {
        format!("{:02} · {}", episode.number, episode.title)
    }
}

fn target_label(language: Language, episode: Option<DownloadEpisode>) -> String {
    episode.map_or_else(
        || language.text("Фильм", "Movie").into(),
        |episode| format!("S{:02}E{:02}", episode.season, episode.number),
    )
}

fn target_labels(language: Language, episodes: &[Option<DownloadEpisode>]) -> String {
    episodes
        .iter()
        .copied()
        .map(|episode| target_label(language, episode))
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::{cell::RefCell, rc::Rc};

    use super::*;

    const SERIES: &str = "trakt:show:42";
    const FILM: &str = "trakt:movie:12";

    fn episode(number: u16) -> DownloadEpisode {
        DownloadEpisode { season: 2, number }
    }

    fn row(season: u16, number: u16) -> EpisodeRow {
        EpisodeRow {
            season,
            number,
            ..EpisodeRow::default()
        }
    }

    fn series() -> MediaCard {
        MediaCard {
            id: SERIES.into(),
            title: "Сериал".into(),
            kind: MediaKind::Series,
            episodes: vec![row(1, 1), row(2, 1), row(2, 2), row(2, 3)],
            ..MediaCard::default()
        }
    }

    fn film() -> MediaCard {
        MediaCard {
            id: FILM.into(),
            title: "Фильм".into(),
            ..MediaCard::default()
        }
    }

    fn find(request: u64, media_id: &str, selection: DownloadSelection) -> UiEvent {
        UiEvent::FindDownloadSources {
            request,
            media_id: media_id.into(),
            selection,
        }
    }

    #[test]
    fn card_entry_searches_exact_selection_and_switching_targets_cancels_the_request() {
        gpui::Application::headless()
            .with_assets(IconAssets)
            .run(|cx| {
                let view = cx.new(|_| KadrView::new());
                let events = Rc::new(RefCell::new(Vec::new()));
                let _subscription = cx.subscribe(&view, {
                    let events = events.clone();
                    move |_, event, _| {
                        if matches!(
                            event,
                            UiEvent::FindDownloadSources { .. }
                                | UiEvent::CancelDownloadSources { .. }
                        ) {
                            events.borrow_mut().push(event.clone());
                        }
                    }
                });
                view.update(cx, |view, cx| {
                    use DownloadDialogCommand::*;
                    let open = Command::DownloadDialog(Open);
                    let search = Command::DownloadDialog(FindEpisodes);
                    view.set_media_detail(Some(film()), cx);
                    assert!(view.download_dialog.is_none());
                    view.run_command(&open, cx);
                    assert!(view.overlay(760., 560., 0., cx).is_some());

                    view.set_media_detail(Some(series()), cx);
                    view.set_catalog_episode(Some((2, 2)), cx);
                    assert!(view.download_dialog.is_none());
                    view.run_command(&open, cx);
                    assert!(view.overlay(420., 420., 0., cx).is_some());
                    view.run_command(&search, cx);
                    view.run_command(
                        &Command::DownloadDialog(Request(2, RequestCommand::BackToEpisodes)),
                        cx,
                    );
                    view.run_command(&Command::DownloadDialog(WholeSeason(false)), cx);
                    view.run_command(&search, cx);
                    view.run_command(&Command::DownloadDialog(ToggleEpisode(7)), cx);
                    view.run_command(&Command::DownloadDialog(ToggleEpisode(3)), cx);
                    view.run_command(&Command::DownloadDialog(ToggleEpisode(1)), cx);
                    view.run_command(&search, cx);

                    view.set_download_source_options(
                        2,
                        DownloadSourceState::Error("Старый ответ".into()),
                        cx,
                    );
                    assert!(matches!(
                        view.download_request_mut(3).unwrap().stage,
                        Stage::Searching
                    ));
                    view.show_source_overlay(cx);
                    assert!(view.source_picker_visible());
                    assert!(view.download_dialog.is_none());
                    view.set_download_enqueue_result(3, Ok(vec![DownloadId::new(11)]), cx);
                    assert!(view.source_picker_visible());
                });
                assert_eq!(
                    events.borrow().as_slice(),
                    [
                        find(1, FILM, DownloadSelection::Film),
                        UiEvent::CancelDownloadSources { request: 1 },
                        find(2, SERIES, DownloadSelection::Season { season: 2 }),
                        UiEvent::CancelDownloadSources { request: 2 },
                        find(
                            3,
                            SERIES,
                            DownloadSelection::Episodes(vec![episode(1), episode(3)])
                        ),
                        UiEvent::CancelDownloadSources { request: 3 },
                    ]
                );
                cx.spawn(async |cx| cx.update(|cx| cx.quit()).unwrap())
                    .detach();
            });
    }

    #[test]
    fn review_uses_exact_handles_and_requires_confirmation_for_each_replacement_review() {
        gpui::Application::headless()
            .with_assets(IconAssets)
            .run(|cx| {
                let view = cx.new(|_| KadrView::new());
                let events = Rc::new(RefCell::new(Vec::new()));
                let _subscription = cx.subscribe(&view, {
                    let events = events.clone();
                    move |_, event, _| {
                        if matches!(
                            event,
                            UiEvent::PrepareDownload { .. } | UiEvent::ConfirmDownload { .. }
                        ) {
                            events.borrow_mut().push(event.clone());
                        }
                    }
                });
                view.update(cx, |view, cx| {
                    use RequestCommand::*;
                    let command = |command| {
                        Command::DownloadDialog(DownloadDialogCommand::Request(1, command))
                    };
                    view.set_media_detail(Some(series()), cx);
                    view.set_catalog_episode(Some((2, 1)), cx);
                    view.run_command(&Command::DownloadDialog(DownloadDialogCommand::Open), cx);
                    view.run_command(
                        &Command::DownloadDialog(DownloadDialogCommand::FindEpisodes),
                        cx,
                    );
                    let source = |index| SourceRow {
                        index,
                        quality: Some("1080p".into()),
                        language: Some("Русский".into()),
                        ..SourceRow::default()
                    };
                    let issue = DownloadSourceIssue {
                        episode: Some(episode(3)),
                        message: "Эпизод ещё не вышел.".into(),
                    };
                    view.set_download_source_options(
                        1,
                        DownloadSourceState::Ready(DownloadSourceOptions {
                            targets: vec![
                                DownloadSourceTarget {
                                    episode: Some(episode(1)),
                                    sources: vec![source(7), source(11)],
                                },
                                DownloadSourceTarget {
                                    episode: Some(episode(2)),
                                    sources: vec![source(5)],
                                },
                            ],
                            common: vec![source(21)],
                            issues: vec![issue.clone()],
                        }),
                        cx,
                    );
                    assert!(view.overlay(760., 560., 0., cx).is_some());

                    let first = ReleaseTarget::Individual(Some(episode(1)));
                    let second = ReleaseTarget::Individual(Some(episode(2)));
                    view.run_command(&command(Choose(first, 5)), cx);
                    view.run_command(&command(Check), cx);
                    view.run_command(&command(Choose(first, 7)), cx);
                    view.run_command(&command(Choose(second, 5)), cx);
                    view.run_command(&command(Choose(ReleaseTarget::Common, 21)), cx);
                    view.run_command(&command(Check), cx);
                    view.set_download_source_review(
                        1,
                        DownloadSourceState::Ready(DownloadSourceReview {
                            confirmation: 8,
                            ready: Vec::new(),
                            replacements: Vec::new(),
                            issues: vec![issue.clone()],
                        }),
                        cx,
                    );
                    view.run_command(&command(Confirm(8)), cx);
                    view.run_command(&command(BackToReleases), cx);

                    view.run_command(&command(Choose(first, 7)), cx);
                    view.run_command(&command(Choose(first, 11)), cx);
                    view.run_command(&command(Choose(second, 5)), cx);
                    view.run_command(&command(Choose(second, 5)), cx);
                    view.run_command(&command(Check), cx);
                    let review = DownloadSourceReview {
                        confirmation: 9,
                        ready: vec![Some(episode(1))],
                        replacements: vec![Some(episode(1))],
                        issues: vec![issue],
                    };
                    view.set_download_source_review(
                        1,
                        DownloadSourceState::Ready(review.clone()),
                        cx,
                    );
                    assert!(view.overlay(380., 420., 0., cx).is_some());
                    view.run_command(&command(Confirm(9)), cx);
                    view.run_command(&command(ToggleReplacement(9)), cx);
                    view.run_command(&command(Confirm(9)), cx);
                    view.set_download_source_review(
                        1,
                        DownloadSourceState::Ready(review.clone()),
                        cx,
                    );
                    assert!(matches!(
                        view.download_request_mut(1).unwrap().stage,
                        Stage::Enqueueing(9)
                    ));
                    view.set_download_source_review(
                        1,
                        DownloadSourceState::Ready(DownloadSourceReview {
                            confirmation: 10,
                            ..review
                        }),
                        cx,
                    );
                    view.run_command(&command(ToggleReplacement(9)), cx);
                    view.run_command(&command(Confirm(10)), cx);
                    view.run_command(&command(ToggleReplacement(10)), cx);
                    view.run_command(&command(Confirm(9)), cx);
                    view.run_command(&command(Confirm(10)), cx);
                    view.run_command(&command(Confirm(10)), cx);
                    view.set_download_enqueue_result(1, Ok(vec![DownloadId::new(11)]), cx);
                    assert!(view.download_dialog.is_none());
                    assert!(view.detail_visible());
                });
                assert_eq!(
                    events.borrow().as_slice(),
                    [
                        UiEvent::PrepareDownload {
                            request: 1,
                            choices: vec![21]
                        },
                        UiEvent::PrepareDownload {
                            request: 1,
                            choices: vec![11]
                        },
                        UiEvent::ConfirmDownload {
                            request: 1,
                            confirmation: 9
                        },
                        UiEvent::ConfirmDownload {
                            request: 1,
                            confirmation: 10
                        },
                    ]
                );
                cx.spawn(async |cx| cx.update(|cx| cx.quit()).unwrap())
                    .detach();
            });
    }

    #[test]
    fn ordinary_card_watches_only_the_exact_ready_copy_including_during_replacement() {
        gpui::Application::headless()
            .with_assets(IconAssets)
            .run(|cx| {
                let view = cx.new(|_| KadrView::new());
                let events = Rc::new(RefCell::new(Vec::new()));
                let _subscription = cx.subscribe(&view, {
                    let events = events.clone();
                    move |_, event, _| {
                        if matches!(event, UiEvent::Download(_) | UiEvent::WatchDetail { .. }) {
                            events.borrow_mut().push(event.clone());
                        }
                    }
                });
                view.update(cx, |view, cx| {
                    let item = |id, episode, state| DownloadItem {
                        id: DownloadId::new(id),
                        episode,
                        state,
                        verified_bytes: 0,
                        total_bytes: None,
                        quality: None,
                        language: None,
                    };
                    view.set_downloads(
                        DownloadsView {
                            titles: vec![
                                DownloadTitle {
                                    media: film(),
                                    items: vec![item(1, None, DownloadState::Ready)],
                                },
                                DownloadTitle {
                                    media: series(),
                                    items: vec![
                                        item(2, Some((2, 1)), DownloadState::Downloading),
                                        item(3, Some((2, 1)), DownloadState::Ready),
                                        item(4, Some((2, 2)), DownloadState::Missing),
                                    ],
                                },
                            ],
                            ..DownloadsView::default()
                        },
                        cx,
                    );

                    view.set_media_detail(Some(film()), cx);
                    let _film = view.detail_page(820., cx);
                    view.run_command(&Command::WatchDetail, cx);
                    view.run_command(&Command::WatchDetailFromStart, cx);
                    view.set_media_detail(Some(series()), cx);
                    view.set_catalog_episode(Some((2, 1)), cx);
                    assert_eq!(
                        view.ready_download(SERIES, Some((2, 1))),
                        Some(DownloadId::new(3))
                    );
                    let _series = view.detail_page(410., cx);
                    view.run_command(&Command::WatchDetail, cx);
                    view.set_catalog_episode(Some((2, 2)), cx);
                    assert_eq!(view.ready_download(SERIES, Some((2, 2))), None);
                    view.run_command(&Command::WatchDetail, cx);
                });
                assert_eq!(
                    events.borrow().as_slice(),
                    [
                        UiEvent::Download(DownloadAction::Play(DownloadId::new(1))),
                        UiEvent::Download(DownloadAction::PlayFromStart(DownloadId::new(1))),
                        UiEvent::Download(DownloadAction::Play(DownloadId::new(3))),
                        UiEvent::WatchDetail {
                            resume: true,
                            preferences: PlaybackOptions::default()
                        },
                    ]
                );
                cx.spawn(async |cx| cx.update(|cx| cx.quit()).unwrap())
                    .detach();
            });
    }
}
