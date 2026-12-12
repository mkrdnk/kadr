use super::PlayerTrack;
use crate::Language;

pub(super) fn labels(track: &PlayerTrack, language: Language) -> (String, Option<String>) {
    let source_language = track.language.as_deref().and_then(|code| {
        let code = code.split(['-', '_']).next()?.to_ascii_lowercase();
        let (ru, en) = match code.as_str() {
            "ru" | "rus" => ("Русский", "Russian"),
            "en" | "eng" => ("Английский", "English"),
            "uk" | "ukr" => ("Украинский", "Ukrainian"),
            "be" | "bel" => ("Белорусский", "Belarusian"),
            "de" | "deu" | "ger" => ("Немецкий", "German"),
            "fr" | "fra" | "fre" => ("Французский", "French"),
            "es" | "spa" => ("Испанский", "Spanish"),
            "it" | "ita" => ("Итальянский", "Italian"),
            "pt" | "por" => ("Португальский", "Portuguese"),
            "ja" | "jpn" => ("Японский", "Japanese"),
            "ko" | "kor" => ("Корейский", "Korean"),
            "zh" | "zho" | "chi" => ("Китайский", "Chinese"),
            "ar" | "ara" => ("Арабский", "Arabic"),
            "hi" | "hin" => ("Хинди", "Hindi"),
            "tr" | "tur" => ("Турецкий", "Turkish"),
            "pl" | "pol" => ("Польский", "Polish"),
            "cs" | "ces" | "cze" => ("Чешский", "Czech"),
            "sk" | "slk" | "slo" => ("Словацкий", "Slovak"),
            "nl" | "nld" | "dut" => ("Нидерландский", "Dutch"),
            "sv" | "swe" => ("Шведский", "Swedish"),
            "no" | "nor" => ("Норвежский", "Norwegian"),
            "da" | "dan" => ("Датский", "Danish"),
            "fi" | "fin" => ("Финский", "Finnish"),
            "el" | "ell" | "gre" => ("Греческий", "Greek"),
            "ro" | "ron" | "rum" => ("Румынский", "Romanian"),
            "hu" | "hun" => ("Венгерский", "Hungarian"),
            "he" | "heb" => ("Иврит", "Hebrew"),
            "fa" | "fas" | "per" => ("Персидский", "Persian"),
            "th" | "tha" => ("Тайский", "Thai"),
            "vi" | "vie" => ("Вьетнамский", "Vietnamese"),
            "id" | "ind" => ("Индонезийский", "Indonesian"),
            "kk" | "kaz" => ("Казахский", "Kazakh"),
            _ => return None,
        };
        Some(language.text(ru, en))
    });
    let mut names = Vec::new();
    let mut kinds = Vec::new();
    let add = |items: &mut Vec<String>, value: &str| {
        if !items.iter().any(|item| item.eq_ignore_ascii_case(value)) {
            items.push(value.to_owned());
        }
    };
    for part in track.title.as_deref().unwrap_or_default().split(['·', '|']) {
        let part = part.trim();
        let kind = track_kind(part, track.subtitle, language);
        if let Some(kind) = kind {
            add(&mut kinds, kind);
            continue;
        }
        let name = part
            .rsplit_once('[')
            .and_then(|(name, suffix)| {
                let kind = track_kind(suffix.strip_suffix(']')?, track.subtitle, language)?;
                add(&mut kinds, kind);
                Some(name.trim())
            })
            .unwrap_or(part);
        if !name.is_empty()
            && !source_language.is_some_and(|label| name.eq_ignore_ascii_case(label))
            && !track
                .language
                .as_deref()
                .is_some_and(|code| name.eq_ignore_ascii_case(code))
        {
            add(&mut names, name);
        }
    }
    if track.subtitle {
        if track.forced {
            add(
                &mut kinds,
                language.text("Только принудительные", "Forced only"),
            );
        }
        if track.hearing_impaired {
            add(&mut kinds, "SDH");
        }
    }
    let primary = source_language
        .map(str::to_owned)
        .or_else(|| (!names.is_empty()).then(|| names.remove(0)))
        .or_else(|| (!kinds.is_empty()).then(|| kinds.remove(0)))
        .unwrap_or_else(|| crate::localized_format!(language, "Дорожка {}", "Track {}", track.id));
    let mut details = names;
    details.extend(kinds);
    if !track.subtitle {
        let codec = match track.codec.as_deref() {
            Some("ac3") => Some("Dolby Digital"),
            Some("eac3") => Some("Dolby Digital Plus"),
            Some("truehd") => Some("Dolby TrueHD"),
            Some("dts") => Some("DTS"),
            Some("aac") => Some("AAC"),
            Some("flac") => Some("FLAC"),
            Some("opus") => Some("Opus"),
            Some("mp3") => Some("MP3"),
            Some(codec) if codec.starts_with("pcm_") => Some("PCM"),
            _ => None,
        };
        let channels = match track.channels {
            Some(count) if count > 0 => Some(crate::localized_format!(
                language,
                "{} кан.",
                "{} ch",
                count
            )),
            _ => None,
        };
        let format = [codec.map(str::to_owned), channels]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" ");
        if !format.is_empty() {
            add(&mut details, &format);
        }
    }
    (primary, (!details.is_empty()).then(|| details.join(" · ")))
}

fn track_kind(value: &str, subtitle: bool, language: Language) -> Option<&'static str> {
    let value = value
        .trim()
        .trim_matches(['[', ']', '(', ')'])
        .trim()
        .to_lowercase();
    let (ru, en) = match value.as_str() {
        "forced" | "forced only" | "только принудительные" if subtitle => {
            ("Только принудительные", "Forced only")
        }
        "full" | "full subtitles" | "полные субтитры" if subtitle => {
            ("Полные субтитры", "Full subtitles")
        }
        "sdh" | "hearing impaired" | "hearing-impaired" if subtitle => ("SDH", "SDH"),
        "dub" | "dubbed" | "dubbing" | "дубляж" if !subtitle => ("Дубляж", "Dub"),
        "original" | "оригинал" if !subtitle => ("Оригинал", "Original"),
        "commentary" | "комментарии" if !subtitle => ("Комментарии", "Commentary"),
        "voice-over" | "voiceover" | "закадровая озвучка" if !subtitle => {
            ("Закадровая озвучка", "Voice-over")
        }
        _ => return None,
    };
    Some(language.text(ru, en))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track() -> PlayerTrack {
        PlayerTrack {
            id: 2,
            subtitle: false,
            selected: false,
            title: None,
            language: None,
            codec: None,
            channels: None,
            forced: false,
            hearing_impaired: false,
        }
    }

    #[test]
    fn separates_language_from_real_track_metadata() {
        let audio = PlayerTrack {
            title: Some("MovieDalen".into()),
            language: Some("rus".into()),
            codec: Some("ac3".into()),
            channels: Some(6),
            ..track()
        };
        assert_eq!(
            labels(&audio, Language::Russian),
            (
                "Русский".into(),
                Some("MovieDalen · Dolby Digital 6 кан.".into())
            )
        );
        let captions = PlayerTrack {
            subtitle: true,
            language: Some("en-US".into()),
            forced: true,
            hearing_impaired: true,
            ..track()
        };
        assert_eq!(
            labels(&captions, Language::English),
            ("English".into(), Some("Forced only · SDH".into()))
        );
    }

    #[test]
    fn localizes_explicit_types_and_deduplicates_flags() {
        let subtitles = PlayerTrack {
            subtitle: true,
            forced: true,
            hearing_impaired: true,
            title: Some("Forced · SDH | SDH".into()),
            language: Some("rus".into()),
            ..track()
        };
        assert_eq!(
            labels(&subtitles, Language::Russian),
            ("Русский".into(), Some("Только принудительные · SDH".into()))
        );
        let audio = PlayerTrack {
            title: Some("Studio [Dub]".into()),
            language: Some("eng".into()),
            ..track()
        };
        assert_eq!(
            labels(&audio, Language::Russian),
            ("Английский".into(), Some("Studio · Дубляж".into()))
        );
    }

    #[test]
    fn unknown_language_and_codec_use_an_unambiguous_track_number() {
        let track = PlayerTrack {
            language: Some("und".into()),
            codec: Some("unknown-codec".into()),
            ..track()
        };
        assert_eq!(labels(&track, Language::English), ("Track 2".into(), None));
    }
}
