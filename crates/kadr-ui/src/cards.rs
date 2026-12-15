//! Shared title artwork and poster presentation.

use std::path::Path;

use gpui::{
    Context, Div, ElementId, ImageSource, ObjectFit, SharedString, Stateful, div, img, prelude::*,
    px, rgb,
};

use super::{Command, KadrView, MediaKind, icon};

const POSTER_GROUP: &str = "poster-card";

impl KadrView {
    /// Transparent interactive shell for both poster grids and compact rows.
    ///
    /// Keep secondary actions outside this shell, so they remain independent
    /// keyboard stops rather than nested click targets.
    pub(super) fn poster_action(
        &self,
        id: impl Into<ElementId>,
        command: Command,
        enabled: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let palette = self.palette;
        self.action(id, command, enabled, cx)
            .min_w_0()
            .rounded_md()
            .text_color(rgb(palette.text))
            .when(enabled, |card| {
                card.group(POSTER_GROUP)
                    .hover(move |style| style.text_color(rgb(palette.accent)))
                    .when(self.keyboard_focus, |card| {
                        card.focus(move |style| style.text_color(rgb(palette.accent)))
                    })
            })
    }

    /// A fixed 2:3 poster with no badge, overlay, or hover background.
    pub(super) fn poster_image(
        &self,
        media_id: &str,
        remote_url: Option<&str>,
        kind: MediaKind,
        width: f32,
    ) -> Div {
        let palette = self.palette;
        let source = self.poster_source(media_id, remote_url);
        let has_image = source.is_some();
        let glyph = match kind {
            MediaKind::Movie => "film",
            MediaKind::Series => "tv",
        };
        div()
            .w(px(width))
            .h(px(width * 1.5))
            .flex_shrink_0()
            .rounded_md()
            .overflow_hidden()
            .group_hover(POSTER_GROUP, |style| style.opacity(0.9))
            .bg(rgb(palette.panel))
            .flex()
            .items_center()
            .justify_center()
            .when_some(source, |poster, source| {
                poster.child(
                    img(source)
                        .size_full()
                        .object_fit(ObjectFit::Cover)
                        .with_loading(move || icon(glyph, 24., palette.muted).into_any_element())
                        .with_fallback(move || icon(glyph, 24., palette.muted).into_any_element()),
                )
            })
            .when(!has_image, |poster| {
                poster.child(icon(glyph, 24., palette.muted))
            })
    }

    fn poster_source(&self, media_id: &str, remote_url: Option<&str>) -> Option<ImageSource> {
        let local = self
            .local_artwork
            .get(media_id)
            .and_then(|artwork| artwork.poster.as_deref());
        artwork_source(local, &[remote_url], self.catalog_enabled())
    }

    pub(super) fn backdrop_source(
        &self,
        media_id: &str,
        backdrop_url: Option<&str>,
        poster_url: Option<&str>,
    ) -> Option<ImageSource> {
        let local = self
            .local_artwork
            .get(media_id)
            .and_then(|artwork| artwork.backdrop.as_deref().or(artwork.poster.as_deref()));
        artwork_source(local, &[backdrop_url, poster_url], self.catalog_enabled())
    }
}

/// Inherit the shell's hover/focus color; constrain even unbroken long titles.
pub(super) fn poster_title(title: impl Into<SharedString>) -> Div {
    div()
        .min_w_0()
        .w_full()
        .line_clamp(1)
        .text_ellipsis()
        .text_size(px(12.))
        .child(title.into())
}

fn artwork_source(
    local: Option<&Path>,
    remote_urls: &[Option<&str>],
    remote_enabled: bool,
) -> Option<ImageSource> {
    local.map(ImageSource::from).or_else(|| {
        remote_urls
            .iter()
            .copied()
            .flatten()
            .find(|url| {
                remote_enabled && (url.starts_with("https://") || url.starts_with("http://"))
            })
            .map(ImageSource::from)
    })
}

#[cfg(test)]
mod tests {
    use gpui::Resource;

    use super::*;

    fn resource(source: Option<ImageSource>) -> Option<Resource> {
        source.map(|source| match source {
            ImageSource::Resource(resource) => resource,
            _ => panic!("expected an image resource"),
        })
    }

    #[test]
    fn remote_artwork_requires_enabled_http_images() {
        for url in [
            "https://example.com/poster.jpg",
            "http://example.com/poster.jpg",
        ] {
            assert_eq!(
                resource(artwork_source(None, &[Some(url)], true)),
                Some(Resource::Uri(url.to_owned().into()))
            );
            assert!(artwork_source(None, &[Some(url)], false).is_none());
        }
        for url in [
            "",
            "file:///poster.jpg",
            "data:image/png;base64,abc",
            "/poster.jpg",
        ] {
            assert!(artwork_source(None, &[Some(url)], true).is_none());
        }
        assert!(artwork_source(None, &[None], true).is_none());
    }

    #[test]
    fn remote_backdrop_preserves_poster_fallback_and_requires_catalog_consent() {
        let mut view = KadrView::new();
        let media_id = "trakt:movie:123";
        let wide = "https://example.org/backdrop.jpg";
        let poster = "https://example.org/poster.jpg";
        let backdrop =
            |view: &KadrView| resource(view.backdrop_source(media_id, Some(wide), Some(poster)));
        assert_eq!(backdrop(&view), None);
        view.catalog_available = true;
        assert_eq!(backdrop(&view), None);
        view.settings = Some(crate::SettingsValues::default());
        assert_eq!(backdrop(&view), Some(Resource::Uri(wide.to_owned().into())));
        for wide in [None, Some("file:///private/image.jpg")] {
            assert_eq!(
                resource(view.backdrop_source(media_id, wide, Some(poster))),
                Some(Resource::Uri(poster.to_owned().into()))
            );
        }
        view.settings.as_mut().unwrap().catalog_enabled = false;
        assert_eq!(backdrop(&view), None);
        view.settings.as_mut().unwrap().catalog_enabled = true;
        view.catalog_available = false;
        assert_eq!(backdrop(&view), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn local_title_artwork_loads_and_updates_without_catalog_networking() {
        use std::{fs, time::Duration};

        use crate::{
            DownloadAction, DownloadId, DownloadItem, DownloadState, DownloadTitle, DownloadsView,
            LocalArtwork, MediaCard, Section, UiEvent,
        };

        // A 1×1 RGB PNG in the managed store's usual .image format.
        let png = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR\x00\x00\x00\x01\x00\x00\x00\x01\x08\x02\x00\x00\x00\x90wS\xde\x00\x00\x00\x0cIDATx\x9cc\x90\xd0\x0b\x07\x00\x00\xff\x00\x9e\xfb\x82\x17+\x00\x00\x00\x00IEND\xaeB\x60\x82";
        let directory =
            std::env::temp_dir().join(format!("kadr-ui-artwork-{}", std::process::id()));
        fs::create_dir(&directory).unwrap();
        let poster_path = directory.join("poster.image");
        let backdrop_path = directory.join("backdrop.image");
        fs::write(&poster_path, png).unwrap();
        fs::write(&backdrop_path, png).unwrap();

        gpui::Application::headless().run(move |cx| {
            let view = cx.new(|_| KadrView::new());
            let media_id = "trakt:movie:123";
            let poster_url = Some("https://example.org/poster.jpg");
            let backdrop_url = Some("https://example.org/backdrop.jpg");
            let load = |resource, cx: &mut gpui::App| {
                let (task, _) = cx.fetch_asset::<gpui::ImgResourceLoader>(&resource);
                cx.background_executor()
                    .block_with_timeout(Duration::from_secs(5), task)
                    .ok()
                    .expect("GPUI image decoding timed out")
                    .unwrap()
            };
            view.update(cx, |view, cx| {
                view.set_local_artwork(
                    media_id.into(),
                    LocalArtwork {
                        poster: Some(poster_path.clone()),
                        backdrop: Some(backdrop_path.clone()),
                    },
                    cx,
                );
                let poster = resource(view.poster_source(media_id, poster_url)).unwrap();
                let backdrop =
                    resource(view.backdrop_source(media_id, backdrop_url, poster_url)).unwrap();
                assert_eq!(poster, Resource::from(poster_path.clone()));
                assert_eq!(backdrop, Resource::from(backdrop_path));
                let bitmap = load(poster.clone(), cx);
                assert_eq!(bitmap.size(0), gpui::size(1.into(), 1.into()));
                assert_eq!(load(backdrop, cx).size(0), bitmap.size(0));
                assert!(view.poster_source("trakt:movie:456", poster_url).is_none());

                let id = DownloadId::new(1);
                view.set_downloads(
                    DownloadsView {
                        titles: vec![DownloadTitle {
                            media: MediaCard {
                                id: media_id.into(),
                                title: "Скачанный фильм".into(),
                                poster_url: poster_url.map(str::to_owned),
                                ..MediaCard::default()
                            },
                            items: vec![DownloadItem {
                                id,
                                episode: None,
                                state: DownloadState::Ready,
                                verified_bytes: 1024,
                                total_bytes: Some(1024),
                                quality: None,
                                language: None,
                            }],
                        }],
                        used_bytes: 1024,
                        free_bytes: None,
                    },
                    cx,
                );
                view.run_command(&Command::Navigate(Section::Transfers), cx);
                assert_eq!(view.page(), Section::Transfers);
                assert!(!view.catalog_enabled());
                assert!(view.accepts(&UiEvent::Download(DownloadAction::Play(id))));
                let _screen = view.downloads_page(800., cx);

                view.set_local_artwork(
                    media_id.into(),
                    LocalArtwork {
                        poster: Some(poster_path),
                        backdrop: None,
                    },
                    cx,
                );
                let backdrop = resource(view.backdrop_source(media_id, backdrop_url, poster_url));
                assert_eq!(backdrop, Some(poster.clone()));
                assert_ne!(load(poster, cx).id, bitmap.id);

                view.set_local_artwork(media_id.into(), LocalArtwork::default(), cx);
                assert!(view.poster_source(media_id, poster_url).is_none());
                assert!(
                    view.backdrop_source(media_id, backdrop_url, poster_url)
                        .is_none()
                );
            });
            cx.spawn(async |cx| cx.update(|cx| cx.quit()).unwrap())
                .detach();
        });
        fs::remove_dir_all(directory).unwrap();
    }
}
