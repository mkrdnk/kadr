use std::{fmt, io};

use serde::{
    Deserialize, Deserializer, Serialize,
    de::{self, MapAccess, Visitor},
};
use serde_json::{Map, Value};

pub(crate) const VERSION: u64 = 1;
pub(crate) const MAX_COMMAND_BYTES: usize = 16 * 1024;
pub(crate) const MAX_PAIR_BYTES: usize = 1024;
pub(crate) const MAX_STATE_BYTES: usize = 128 * 1024;
const MAX_INPUT_BYTES: usize = 2048;
const MAX_INPUT_ID_BYTES: usize = 64;
const MAX_TRACK_ID_BYTES: usize = 256;
const MAX_DEVICE_NAME_BYTES: usize = 64;

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Up,
    Down,
    Left,
    Right,
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Navigate,
    Select,
    Back,
    Home,
    Search,
    InputText,
    SubmitText,
    TogglePlayback,
    SeekRelative,
    SeekTo,
    SetVolume,
    ToggleMute,
    ToggleFullscreen,
    SelectAudioTrack,
    SelectSubtitleTrack,
    ToggleSubtitles,
}

#[derive(Clone, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Command {
    Navigate {
        direction: Direction,
    },
    Select,
    Back,
    Home,
    Search,
    InputText {
        text: String,
        #[serde(default, deserialize_with = "present_string")]
        input_id: Option<String>,
    },
    SubmitText {
        #[serde(default, deserialize_with = "present_string")]
        input_id: Option<String>,
    },
    TogglePlayback,
    SeekRelative {
        seconds: i64,
    },
    SeekTo {
        seconds: u64,
    },
    SetVolume {
        volume: u8,
    },
    ToggleMute,
    ToggleFullscreen,
    SelectAudioTrack {
        id: String,
    },
    SelectSubtitleTrack {
        #[serde(deserialize_with = "Deserialize::deserialize")]
        id: Option<String>,
    },
    ToggleSubtitles,
}

impl Command {
    pub fn action(&self) -> Action {
        match self {
            Self::Navigate { .. } => Action::Navigate,
            Self::Select => Action::Select,
            Self::Back => Action::Back,
            Self::Home => Action::Home,
            Self::Search => Action::Search,
            Self::InputText { .. } => Action::InputText,
            Self::SubmitText { .. } => Action::SubmitText,
            Self::TogglePlayback => Action::TogglePlayback,
            Self::SeekRelative { .. } => Action::SeekRelative,
            Self::SeekTo { .. } => Action::SeekTo,
            Self::SetVolume { .. } => Action::SetVolume,
            Self::ToggleMute => Action::ToggleMute,
            Self::ToggleFullscreen => Action::ToggleFullscreen,
            Self::SelectAudioTrack { .. } => Action::SelectAudioTrack,
            Self::SelectSubtitleTrack { .. } => Action::SelectSubtitleTrack,
            Self::ToggleSubtitles => Action::ToggleSubtitles,
        }
    }

    pub(crate) fn parse(text: &str) -> Result<Self, ProtocolError> {
        let fields = versioned_fields(text.as_bytes(), MAX_COMMAND_BYTES)?;
        let field_count = fields.len();
        let command = serde_json::from_value::<Self>(Value::Object(fields))
            .map_err(|_| ProtocolError::Invalid)?;
        let valid = match &command {
            Self::InputText { text, input_id } => {
                text.len() <= MAX_INPUT_BYTES
                    && !text
                        .chars()
                        .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
                    && valid_input_id(input_id.as_deref())
            }
            Self::SubmitText { input_id } => valid_input_id(input_id.as_deref()),
            Self::SetVolume { volume } => *volume <= 100,
            Self::SelectAudioTrack { id } | Self::SelectSubtitleTrack { id: Some(id) } => {
                !id.is_empty() && id.len() <= MAX_TRACK_ID_BYTES
            }
            Self::Navigate { .. }
            | Self::SeekRelative { .. }
            | Self::SeekTo { .. }
            | Self::SelectSubtitleTrack { id: None } => true,
            // Serde internally tagged unit variants accept extra fields.
            _ => field_count == 1,
        };
        valid.then_some(command).ok_or(ProtocolError::Invalid)
    }
}

fn present_string<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    String::deserialize(deserializer).map(Some)
}

fn valid_input_id(id: Option<&str>) -> bool {
    id.is_none_or(|id| {
        !id.is_empty()
            && id.len() <= MAX_INPUT_ID_BYTES
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
    })
}

impl fmt::Debug for Command {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.action().fmt(f)
    }
}

#[derive(Clone, Default, PartialEq, Serialize)]
pub struct Snapshot {
    pub screen: String,
    pub screen_label: String,
    pub active_title: Option<String>,
    pub actions: Vec<Action>,
    pub text_input: Option<TextInput>,
    pub playback: Option<Playback>,
}

#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct TextInput {
    pub id: String,
    pub label: String,
    pub text: String,
}

#[derive(Clone, PartialEq, Serialize)]
pub struct Playback {
    pub title: String,
    pub episode: Option<String>,
    pub position: Option<f64>,
    pub duration: Option<f64>,
    pub seekable: bool,
    pub paused: bool,
    pub muted: bool,
    pub buffering: bool,
    pub volume: u8,
    pub fullscreen: bool,
    pub audio_tracks: Vec<Track>,
    pub subtitle_tracks: Vec<Track>,
}

#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct Track {
    pub id: String,
    pub label: String,
    pub selected: bool,
}

#[derive(Serialize)]
struct StateEnvelope<'a> {
    version: u64,
    #[serde(rename = "type")]
    kind: &'static str,
    state: &'a Snapshot,
}

impl Snapshot {
    pub(crate) fn encoded(&self) -> Option<String> {
        let mut output = BoundedState(Vec::new());
        serde_json::to_writer(
            &mut output,
            &StateEnvelope {
                version: VERSION,
                kind: "state",
                state: self,
            },
        )
        .ok()?;
        String::from_utf8(output.0).ok()
    }
}

struct BoundedState(Vec<u8>);

impl io::Write for BoundedState {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if data.len() > MAX_STATE_BYTES - self.0.len() {
            return Err(io::Error::other("remote state exceeds the size limit"));
        }
        self.0.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ProtocolError {
    Invalid,
    Oversize,
    UnsupportedVersion,
}

#[derive(Deserialize)]
#[serde(untagged)]
pub(crate) enum PairRequest {
    Token(TokenRequest),
    Pin(PinRequest),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TokenRequest {
    pub token: String,
    pub name: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PinRequest {
    pub pin: String,
    pub name: String,
}

impl PairRequest {
    pub(crate) fn parse(body: &[u8]) -> Result<Self, ProtocolError> {
        let fields = versioned_fields(body, MAX_PAIR_BYTES)?;
        let mut request = serde_json::from_value::<Self>(Value::Object(fields))
            .map_err(|_| ProtocolError::Invalid)?;
        let name = match &mut request {
            Self::Token(request)
                if request.token.len() == 43
                    && request
                        .token
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')) =>
            {
                &mut request.name
            }
            Self::Pin(request)
                if request.pin.len() == 6 && request.pin.bytes().all(|b| b.is_ascii_digit()) =>
            {
                &mut request.name
            }
            _ => return Err(ProtocolError::Invalid),
        };
        let trimmed = name.trim();
        if trimmed.is_empty()
            || trimmed.len() > MAX_DEVICE_NAME_BYTES
            || name.chars().any(char::is_control)
        {
            return Err(ProtocolError::Invalid);
        }
        *name = trimmed.to_owned();
        Ok(request)
    }
}

fn versioned_fields(body: &[u8], limit: usize) -> Result<Map<String, Value>, ProtocolError> {
    if body.len() > limit {
        return Err(ProtocolError::Oversize);
    }
    let Fields(mut fields) =
        serde_json::from_slice::<Fields>(body).map_err(|_| ProtocolError::Invalid)?;
    match fields.remove("version").and_then(|value| value.as_u64()) {
        Some(VERSION) => Ok(fields),
        Some(_) => Err(ProtocolError::UnsupportedVersion),
        None => Err(ProtocolError::Invalid),
    }
}

struct Fields(Map<String, Value>);

impl<'de> Deserialize<'de> for Fields {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct ObjectVisitor;

        impl<'de> Visitor<'de> for ObjectVisitor {
            type Value = Fields;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a remote protocol object with unique fields")
            }

            fn visit_map<A>(self, mut entries: A) -> Result<Fields, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut fields = Map::new();
                while let Some((key, value)) = entries.next_entry()? {
                    if fields.insert(key, value).is_some() {
                        return Err(de::Error::custom("duplicate remote protocol field"));
                    }
                }
                Ok(Fields(fields))
            }
        }

        deserializer.deserialize_map(ObjectVisitor)
    }
}
