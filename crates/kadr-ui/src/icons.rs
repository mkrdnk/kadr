use gpui::{
    AssetSource, ImageSource, Img, Resource, Result, SharedString, Styled, Svg, img, px, rgb, svg,
};
use std::borrow::Cow;

use crate::Palette;

const LOGO: &str = include_str!("../../../packaging/branding/logo.svg");
const MARK: &str = include_str!("../../../packaging/branding/mark.svg");

/// The native shell's glyphs and branding, embedded locally.
pub struct IconAssets;

macro_rules! glyph {
    ($path:literal) => {
        concat!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="black" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"><path d=""#,
            $path,
            r#""/></svg>"#
        )
    };
}

// Mirror the chevron and move the upright digits to its inside edge.
macro_rules! seek_glyph {
    ($chevron_transform:literal, $digits_transform:literal) => {
        concat!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="black" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"><path transform=""#,
            $chevron_transform,
            r#"" d="M7.8 6.7 2.5 12l5.3 5.3"/><path stroke-width="1.25" transform=""#,
            $digits_transform,
            r#"" d="m11 9.6 2-1.8v8.4m3.5-6a2.5 2.5 0 0 1 5 0v3.6a2.5 2.5 0 0 1-5 0z"/></svg>"#
        )
    };
}

impl AssetSource for IconAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        let data = match path {
            "kadr/branding/dark/logo.svg" => return Ok(Some(brand_asset(LOGO, Palette::DARK))),
            "kadr/branding/dark/mark.svg" => return Ok(Some(brand_asset(MARK, Palette::DARK))),
            "kadr/branding/light/logo.svg" => return Ok(Some(brand_asset(LOGO, Palette::LIGHT))),
            "kadr/branding/light/mark.svg" => return Ok(Some(brand_asset(MARK, Palette::LIGHT))),
            // Monochrome Trakt mark from https://developer.trakt.tv/favicon.svg
            "kadr/trakt.svg" => {
                r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 61 61" fill="none" stroke="black" stroke-width="6" stroke-linecap="round" stroke-linejoin="round"><path d="M56 38.95A27.5 27.5 0 1 1 36.19 3.2M16.93 27.11L35.82 42.96M29.92 34.75L53.89 6.17M56.69 18.31L42.49 35.24M26.88 22.41L23.36 19.45"/></svg>"#
            }
            "kadr/home.svg" => glyph!("m3 10 9-7 9 7M5 9v11h14V9M9 20v-6h6v6"),
            "kadr/film.svg" => glyph!(
                "M5 4h14a2 2 0 0 1 2 2v12a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V6a2 2 0 0 1 2-2ZM7 4v16m10-16v16M3 9h4m10 0h4M3 15h4m10 0h4"
            ),
            "kadr/tv.svg" => glyph!(
                "M5 6h14a2 2 0 0 1 2 2v10a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2Zm3-4 4 4 4-4"
            ),
            "kadr/bookmark.svg" => glyph!("M6 3h12v18l-6-4-6 4Z"),
            "kadr/bookmark-solid.svg" => {
                r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M7 3h10a1 1 0 0 1 1 1v15.3a.8.8 0 0 1-1.25.65L12 16.7l-4.75 3.25A.8.8 0 0 1 6 19.3V4a1 1 0 0 1 1-1Z"/></svg>"#
            }
            "kadr/ellipsis.svg" => {
                r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><circle cx="5" cy="12" r="1.7"/><circle cx="12" cy="12" r="1.7"/><circle cx="19" cy="12" r="1.7"/></svg>"#
            }
            "kadr/watchlist.svg" => glyph!("M3 5h18M3 11h10M3 17h7M16 11l6 4-6 4Z"),
            "kadr/clock.svg" => glyph!("M21 12a9 9 0 1 1-18 0 9 9 0 1 1 18 0Zm-9-5v5l3 2"),
            "kadr/download.svg" => glyph!("M12 3v12m-4-4 4 4 4-4M5 20h14"),
            "kadr/player-settings.svg" => glyph!(
                "m9 3-.5 2.5-2 .9-2.2-.9L2.5 8.6l1.8 1.7v2.5l-1.8 1.7 1.8 3.1 2.2-.9 2 .9L9 20h3.7l.5-2.4 2-.9 2.2.9 1.8-3.1-1.8-1.7v-2.5l1.8-1.7-1.8-3.1-2.2.9-2-.9-.5-2.5ZM14 11.5a3 3 0 1 1-6 0 3 3 0 0 1 6 0Z"
            ),
            "kadr/play-solid.svg" => {
                r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M8 4.8a1 1 0 0 0-1.5.9v12.6a1 1 0 0 0 1.5.9l11-6.3a1 1 0 0 0 0-1.8z"/></svg>"#
            }
            "kadr/pause-solid.svg" => {
                r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect x="7" y="5" width="3.5" height="14" rx="1"/><rect x="13.5" y="5" width="3.5" height="14" rx="1"/></svg>"#
            }
            "kadr/info.svg" => glyph!("M21 12a9 9 0 1 1-18 0 9 9 0 0 1 18 0ZM12 11v5m0-8v.1"),
            "kadr/settings.svg" => glyph!("M4 6h16M4 12h16M4 18h16M8 4v4m8 2v4m-6 2v4"),
            "kadr/sliders.svg" => {
                glyph!("M4 6h9m4 0h3M4 12h3m4 0h9M4 18h7m4 0h5m-7-14v4m-6 2v4m4 2v4")
            }
            "kadr/search.svg" => glyph!("M18 11a7 7 0 1 1-14 0 7 7 0 1 1 14 0Zm-2 5 4 4"),
            "kadr/play.svg" => glyph!("m8 5 11 7-11 7Z"),
            "kadr/plus.svg" => glyph!("M12 5v14M5 12h14"),
            "kadr/check.svg" => glyph!("m5 12 4 4L19 6"),
            "kadr/chevron.svg" => glyph!("m9 18 6-6-6-6"),
            "kadr/back.svg" => glyph!("m15 18-6-6 6-6"),
            "kadr/close.svg" => glyph!("m6 6 12 12M18 6 6 18"),
            "kadr/minimize.svg" => glyph!("M6 17h12"),
            "kadr/maximize.svg" => glyph!("M6 6h12v12H6z"),
            "kadr/restore.svg" => glyph!("M9 5h10v10M5 9h10v10H5z"),
            "kadr/panel-left.svg" => glyph!(
                "M5 4h14a2 2 0 0 1 2 2v12a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V6a2 2 0 0 1 2-2Zm4 0v16"
            ),
            "kadr/link.svg" => glyph!(
                "M10 13a4 4 0 0 0 6 .3l3-3a4 4 0 0 0-5.7-5.7L11.6 6m2.4 5a4 4 0 0 0-6-.3l-3 3a4 4 0 0 0 5.7 5.7l1.7-1.4"
            ),
            "kadr/pause.svg" => glyph!("M9 5v14m6-14v14"),
            "kadr/rewind.svg" => seek_glyph!("translate(0 0)", "translate(0 0)"),
            "kadr/forward.svg" => seek_glyph!("translate(24 0) scale(-1 1)", "translate(-8.5 0)"),
            "kadr/next.svg" => glyph!("m5 5 10 7-10 7zM19 5v14"),
            "kadr/volume.svg" => {
                glyph!("M3 9h4l5-4v14l-5-4H3zm12 0a4 4 0 0 1 0 6m2-9a8 8 0 0 1 0 12")
            }
            "kadr/muted.svg" => glyph!("M3 9h4l5-4v14l-5-4H3zm13 1 5 5m0-5-5 5"),
            "kadr/audio.svg" => glyph!("M4 13v-2a8 8 0 0 1 16 0v2M4 12h4v7H4zm12 0h4v7h-4z"),
            "kadr/captions.svg" => glyph!("M3 5h18v14H3zm4 5h3m4 0h3m-10 4h6m3 0h1"),
            "kadr/fullscreen.svg" => glyph!("M9 4H4v5m11-5h5v5M4 15v5h5m11-5v5h-5"),
            "kadr/fullscreen-exit.svg" => glyph!("M4 9h5V4m11 5h-5V4M9 20v-5H4m11 5v-5h5"),
            "kadr/mini-player.svg" => glyph!("M3 5h18v14H3zm10 8h8v6h-8z"),
            "kadr/retry.svg" => glyph!("M3 10a9 9 0 1 1 1 8M3 4v6h6"),
            _ => return Ok(None),
        };
        Ok(Some(Cow::Borrowed(data.as_bytes())))
    }

    fn list(&self, _: &str) -> Result<Vec<SharedString>> {
        Ok(Vec::new())
    }
}

fn brand_asset(svg: &str, palette: Palette) -> Cow<'static, [u8]> {
    let svg = svg
        .replace("#141416", &format!("#{:06x}", palette.sidebar))
        .replace("#EAE2CF", &format!("#{:06x}", palette.text))
        .replace("#A4B8D3", &format!("#{:06x}", palette.accent));
    Cow::Owned(svg.into_bytes())
}

pub(super) fn sidebar_brand(collapsed: bool, palette: Palette) -> Img {
    let theme = if palette.is_dark { "dark" } else { "light" };
    let artwork = if collapsed { "mark" } else { "logo" };
    let path = format!("kadr/branding/{theme}/{artwork}.svg");
    // GPUI's image loader rasterizes the full-color SVG at twice its native size.
    let image = img(ImageSource::Resource(Resource::Embedded(path.into()))).flex_shrink_0();
    if collapsed {
        // The visible mark occupies the center 176 × 80 of the 256 × 256 image.
        image.size(px(40.))
    } else {
        const WIDTH: f32 = 108.;
        image.w(px(WIDTH)).h(px(WIDTH * 90. / 478.))
    }
}

pub(super) fn icon(name: &str, size: f32, color: u32) -> Svg {
    svg()
        .path(format!("kadr/{name}.svg"))
        .size(px(size))
        .flex_shrink_0()
        .text_color(rgb(color))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_sidebar_brand_uses_each_palettes_fills() {
        for (theme, palette) in [("dark", Palette::DARK), ("light", Palette::LIGHT)] {
            let fill = |color| format!("fill=\"#{color:06x}\"");
            let logo = IconAssets
                .load(&format!("kadr/branding/{theme}/logo.svg"))
                .unwrap()
                .unwrap();
            let logo = std::str::from_utf8(&logo).unwrap();
            assert!(logo.contains(&fill(palette.text)));
            assert!(logo.contains(&fill(palette.sidebar)));
            assert!(logo.contains(&fill(palette.accent)));
            assert!(!logo.contains("<text"));

            let mark = IconAssets
                .load(&format!("kadr/branding/{theme}/mark.svg"))
                .unwrap()
                .unwrap();
            let mark = std::str::from_utf8(&mark).unwrap();
            assert!(mark.contains(&fill(palette.text)));
            assert!(!mark.contains(&fill(palette.sidebar)));
        }
    }
}
