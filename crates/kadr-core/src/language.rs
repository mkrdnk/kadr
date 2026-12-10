/// Language of the application interface.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Language {
    #[default]
    Russian,
    English,
}

impl Language {
    pub const fn text<'a>(self, russian: &'a str, english: &'a str) -> &'a str {
        match self {
            Self::Russian => russian,
            Self::English => english,
        }
    }

    pub const fn code(self) -> &'static str {
        self.text("ru", "en")
    }
}

/// Format either translation with the same arguments and normal Rust format checking.
#[macro_export]
macro_rules! localized_format {
    ($language:expr, $russian:literal, $english:literal $(, $argument:expr)* $(,)?) => {
        match $language {
            $crate::language::Language::Russian => format!($russian $(, $argument)*),
            $crate::language::Language::English => format!($english $(, $argument)*),
        }
    };
}
