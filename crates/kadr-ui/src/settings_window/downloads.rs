use gpui::{Context, Window};

use super::{
    Confirmation, SettingsAction, SettingsDownloadClearPreview, SettingsDownloadClearRequest,
    SettingsIntent, SettingsStatus, SettingsWindow,
};

const CLEAR_DOWNLOADS: SettingsAction = SettingsAction::ClearDownloads;

#[derive(Default, PartialEq, Eq)]
pub(super) enum DownloadClearPreviewState {
    #[default]
    Idle,
    Pending(SettingsDownloadClearRequest),
    Empty,
}

impl SettingsWindow {
    pub(super) fn request_download_clear_preview(&mut self) -> Option<SettingsIntent> {
        if self.confirmation.is_some() || !self.action_available(CLEAR_DOWNLOADS) {
            return None;
        }
        let request = SettingsDownloadClearRequest(self.next_download_clear_request);
        self.next_download_clear_request = self.next_download_clear_request.wrapping_add(1);
        self.download_clear_preview = DownloadClearPreviewState::Pending(request);
        self.action_status.remove(&CLEAR_DOWNLOADS);
        Some(SettingsIntent::PreviewClearDownloads(request))
    }

    /// Resolve a preview intent, including dispatch failures. Returns true when
    /// the controller should retain the corresponding removal plan for confirmation.
    pub fn set_download_clear_preview(
        &mut self,
        request: SettingsDownloadClearRequest,
        result: Result<SettingsDownloadClearPreview, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if let Some(confirmation) = self.receive_download_clear_preview(request, result) {
            self.open_confirmation(confirmation, window, cx);
            true
        } else {
            cx.notify();
            false
        }
    }

    fn receive_download_clear_preview(
        &mut self,
        request: SettingsDownloadClearRequest,
        result: Result<SettingsDownloadClearPreview, String>,
    ) -> Option<Confirmation> {
        if self.download_clear_preview != DownloadClearPreviewState::Pending(request) {
            return None;
        }
        self.download_clear_preview = DownloadClearPreviewState::Idle;
        match result {
            Err(message) => {
                self.action_status
                    .insert(CLEAR_DOWNLOADS, SettingsStatus::Error(message));
            }
            Ok(_) if !self.action_available(CLEAR_DOWNLOADS) => {}
            Ok(preview) if preview.films == 0 && preview.episodes == 0 => {
                self.download_clear_preview = DownloadClearPreviewState::Empty;
            }
            Ok(_) if self.confirmation.is_some() => {
                self.action_status.insert(
                    CLEAR_DOWNLOADS,
                    SettingsStatus::Error(
                        self.language()
                            .text(
                                "Повторите попытку после закрытия диалога.",
                                "Close the dialog and try again.",
                            )
                            .into(),
                    ),
                );
            }
            Ok(preview) => return Some(Confirmation::ClearDownloads { request, preview }),
        }
        None
    }

    pub(super) fn finish_download_clear_confirmation(
        &mut self,
        request: SettingsDownloadClearRequest,
        confirmed: bool,
    ) -> SettingsIntent {
        if confirmed && self.action_available(CLEAR_DOWNLOADS) {
            self.action_status
                .insert(CLEAR_DOWNLOADS, SettingsStatus::Applying);
            SettingsIntent::ConfirmClearDownloads(request)
        } else {
            SettingsIntent::CancelClearDownloads(request)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings_window::SettingsModel;

    const PREVIEW: SettingsDownloadClearPreview = SettingsDownloadClearPreview {
        films: 1,
        episodes: 3,
        bytes: 42_000,
    };

    fn available_window() -> SettingsWindow {
        SettingsWindow::new(SettingsModel {
            downloads_clear_available: true,
            ..SettingsModel::default()
        })
    }

    fn request_preview(view: &mut SettingsWindow) -> SettingsDownloadClearRequest {
        let Some(SettingsIntent::PreviewClearDownloads(request)) =
            view.request_download_clear_preview()
        else {
            panic!("expected preview intent");
        };
        request
    }

    #[test]
    fn confirms_only_the_matching_preview_and_blocks_while_deleting() {
        let mut view = available_window();
        let request = request_preview(&mut view);
        assert!(view.request_download_clear_preview().is_none());
        assert!(
            view.receive_download_clear_preview(SettingsDownloadClearRequest(99), Ok(PREVIEW))
                .is_none()
        );
        let Some(Confirmation::ClearDownloads {
            request: confirmed_request,
            preview,
        }) = view.receive_download_clear_preview(request, Ok(PREVIEW))
        else {
            panic!("expected clear confirmation");
        };
        assert_eq!(preview, PREVIEW);
        assert_eq!(confirmed_request, request);
        assert!(!view.action_status.contains_key(&CLEAR_DOWNLOADS));
        assert!(matches!(
            view.finish_download_clear_confirmation(confirmed_request, true),
            SettingsIntent::ConfirmClearDownloads(id) if id == request
        ));
        assert!(view.request_download_clear_preview().is_none());
        assert!(
            view.receive_download_clear_preview(request, Ok(PREVIEW))
                .is_none()
        );
    }

    #[test]
    fn empty_and_failed_previews_allow_retry_without_a_confirmation() {
        let mut view = available_window();
        let request = request_preview(&mut view);
        let empty = SettingsDownloadClearPreview {
            films: 0,
            episodes: 0,
            bytes: 0,
        };
        assert!(
            view.receive_download_clear_preview(request, Ok(empty))
                .is_none()
        );
        assert!(matches!(
            view.download_clear_preview,
            DownloadClearPreviewState::Empty
        ));

        let retry = request_preview(&mut view);
        assert_ne!(retry, request);
        assert!(
            view.receive_download_clear_preview(retry, Err("Ошибка".into()))
                .is_none()
        );
        assert_eq!(
            view.action_status.get(&CLEAR_DOWNLOADS),
            Some(&SettingsStatus::Error("Ошибка".into()))
        );
        assert_ne!(request_preview(&mut view), retry);
    }

    #[test]
    fn unavailability_blocks_preview_and_discards_an_open_confirmation() {
        let mut view = SettingsWindow::new(SettingsModel::default());
        assert!(view.request_download_clear_preview().is_none());

        view.model.downloads_clear_available = true;
        let pending = request_preview(&mut view);
        view.model.downloads_clear_available = false;
        assert!(
            view.receive_download_clear_preview(pending, Ok(PREVIEW))
                .is_none()
        );

        view.model.downloads_clear_available = true;
        let request = request_preview(&mut view);
        assert!(
            view.receive_download_clear_preview(request, Ok(PREVIEW))
                .is_some()
        );
        view.model.downloads_clear_available = false;
        assert!(matches!(
            view.finish_download_clear_confirmation(request, true),
            SettingsIntent::CancelClearDownloads(id) if id == request
        ));
        assert!(!view.action_status.contains_key(&CLEAR_DOWNLOADS));
    }

    #[test]
    fn cancelling_a_confirmation_releases_the_preview_and_allows_retry() {
        let mut view = available_window();
        let request = request_preview(&mut view);
        assert!(
            view.receive_download_clear_preview(request, Ok(PREVIEW))
                .is_some()
        );
        assert!(matches!(
            view.finish_download_clear_confirmation(request, false),
            SettingsIntent::CancelClearDownloads(id) if id == request
        ));
        assert_ne!(request_preview(&mut view), request);
    }

    #[test]
    fn a_late_preview_preserves_the_open_cache_confirmation() {
        let mut view = available_window();
        let request = request_preview(&mut view);
        view.confirmation = Some(Confirmation::Action(SettingsAction::ClearCache));
        assert!(
            view.receive_download_clear_preview(request, Ok(PREVIEW))
                .is_none()
        );
        assert!(matches!(
            view.confirmation,
            Some(Confirmation::Action(SettingsAction::ClearCache))
        ));
        assert!(view.request_download_clear_preview().is_none());
    }
}
