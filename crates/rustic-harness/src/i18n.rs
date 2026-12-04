//! Interface languages (HAR-12): message tables, plural categories and
//! text direction for the browser's own words.
//!
//! Every string the strip and the browser's pages show is a [`Message`]
//! with an English text and a translation per shipped language. A
//! language without a translation for a message falls back to English, so
//! a partial table never shows a blank. Counted messages pick a plural
//! form by the CLDR category of the count ([`plural`]): English and
//! German have `one` and `other`; Arabic has all six. Arabic and Hebrew
//! run right to left, which mirrors the strip (`Strip::rtl`).

/// A shipped interface language.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum Language {
    /// English (the source language).
    English,
    /// German.
    German,
    /// Arabic (right to left).
    Arabic,
    /// Hebrew (right to left).
    Hebrew,
}

impl Language {
    /// Every shipped language.
    pub const ALL: [Self; 4] = [Self::English, Self::German, Self::Arabic, Self::Hebrew];

    /// The language for a BCP 47 tag (`de-AT` is German, `iw` Hebrew),
    /// English for anything not shipped.
    pub fn from_tag(tag: &str) -> Self {
        let primary = tag
            .split(['-', '_'])
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        match primary.as_str() {
            "de" => Self::German,
            "ar" => Self::Arabic,
            "he" | "iw" => Self::Hebrew,
            _ => Self::English,
        }
    }

    /// The language's tag.
    pub const fn tag(self) -> &'static str {
        match self {
            Self::English => "en",
            Self::German => "de",
            Self::Arabic => "ar",
            Self::Hebrew => "he",
        }
    }

    /// Whether the language runs right to left.
    pub const fn rtl(self) -> bool {
        matches!(self, Self::Arabic | Self::Hebrew)
    }
}

/// A CLDR plural category.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum Plural {
    /// zero
    Zero,
    /// one
    One,
    /// two
    Two,
    /// few
    Few,
    /// many
    Many,
    /// other
    Other,
}

/// The plural category of a whole count in a language (CLDR 46 integer
/// rules).
pub fn plural(language: Language, n: u64) -> Plural {
    match language {
        Language::English | Language::German => {
            if n == 1 {
                Plural::One
            } else {
                Plural::Other
            }
        }
        Language::Hebrew => match n {
            1 => Plural::One,
            2 => Plural::Two,
            _ => Plural::Other,
        },
        Language::Arabic => match (n, n % 100) {
            (0, _) => Plural::Zero,
            (1, _) => Plural::One,
            (2, _) => Plural::Two,
            (_, 3..=10) => Plural::Few,
            (_, 11..=99) => Plural::Many,
            _ => Plural::Other,
        },
    }
}

/// A message of the browser's own interface.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum Message {
    /// "New tab"
    NewTab,
    /// "Not secure"
    NotSecure,
    /// "Settings"
    Settings,
    /// "History"
    History,
    /// "Bookmarks"
    Bookmarks,
    /// "Downloads"
    Downloads,
    /// "Shields"
    Shields,
    /// "Private"
    Private,
    /// "Allow"
    Allow,
    /// "Block"
    Block,
    /// "No matches"
    NoMatches,
    /// "{n} blocked" (counted)
    Blocked,
    /// "{n} of {m}" (find results)
    MatchOf,
}

impl Message {
    /// Every message.
    pub const ALL: [Self; 13] = [
        Self::NewTab,
        Self::NotSecure,
        Self::Settings,
        Self::History,
        Self::Bookmarks,
        Self::Downloads,
        Self::Shields,
        Self::Private,
        Self::Allow,
        Self::Block,
        Self::NoMatches,
        Self::Blocked,
        Self::MatchOf,
    ];
}

/// The message's text in `language` for plural category `form` (ignored
/// by uncounted messages); `{n}` and `{m}` are filled by [`format`].
fn text(language: Language, message: Message, form: Plural) -> Option<&'static str> {
    use Language::*;
    use Message::*;
    Some(match (language, message) {
        (English, NewTab) => "New tab",
        (English, NotSecure) => "Not secure",
        (English, Settings) => "Settings",
        (English, History) => "History",
        (English, Bookmarks) => "Bookmarks",
        (English, Downloads) => "Downloads",
        (English, Shields) => "Shields",
        (English, Private) => "Private",
        (English, Allow) => "Allow",
        (English, Block) => "Block",
        (English, NoMatches) => "No matches",
        (English, Blocked) => "{n} blocked",
        (English, MatchOf) => "{n} of {m}",
        (German, NewTab) => "Neuer Tab",
        (German, NotSecure) => "Nicht sicher",
        (German, Settings) => "Einstellungen",
        (German, History) => "Verlauf",
        (German, Bookmarks) => "Lesezeichen",
        (German, Downloads) => "Downloads",
        (German, Shields) => "Shields",
        (German, Private) => "Privat",
        (German, Allow) => "Erlauben",
        (German, Block) => "Blockieren",
        (German, NoMatches) => "Keine Treffer",
        (German, Blocked) => "{n} blockiert",
        (German, MatchOf) => "{n} von {m}",
        (Arabic, NewTab) => "علامة تبويب جديدة",
        (Arabic, NotSecure) => "غير آمن",
        (Arabic, Settings) => "الإعدادات",
        (Arabic, History) => "السجل",
        (Arabic, Bookmarks) => "الإشارات المرجعية",
        (Arabic, Downloads) => "التنزيلات",
        (Arabic, Private) => "خاص",
        (Arabic, Allow) => "السماح",
        (Arabic, Block) => "الحظر",
        (Arabic, NoMatches) => "لا توجد نتائج",
        (Arabic, Blocked) => match form {
            Plural::Zero => "لم يُحظر شيء",
            Plural::One => "طلب واحد محظور",
            Plural::Two => "طلبان محظوران",
            Plural::Few => "{n} طلبات محظورة",
            Plural::Many | Plural::Other => "{n} طلبًا محظورًا",
        },
        (Arabic, MatchOf) => "{n} من {m}",
        (Hebrew, NewTab) => "כרטיסייה חדשה",
        (Hebrew, NotSecure) => "לא מאובטח",
        (Hebrew, Settings) => "הגדרות",
        (Hebrew, History) => "היסטוריה",
        (Hebrew, Bookmarks) => "סימניות",
        (Hebrew, Downloads) => "הורדות",
        (Hebrew, Private) => "פרטי",
        (Hebrew, Allow) => "אישור",
        (Hebrew, Block) => "חסימה",
        (Hebrew, NoMatches) => "אין התאמות",
        (Hebrew, Blocked) => match form {
            Plural::One => "בקשה אחת נחסמה",
            Plural::Two => "שתי בקשות נחסמו",
            _ => "{n} בקשות נחסמו",
        },
        (Hebrew, MatchOf) => "{n} מתוך {m}",
        _ => return None,
    })
}

/// A message in `language` (English where it has no translation).
pub fn get(language: Language, message: Message) -> &'static str {
    text(language, message, Plural::Other)
        .or_else(|| text(Language::English, message, Plural::Other))
        .unwrap_or_default()
}

/// A counted message in `language`, with `{n}` and `{m}` filled.
pub fn format(language: Language, message: Message, n: u64, m: u64) -> String {
    let form = plural(language, n);
    let pattern = text(language, message, form)
        .or_else(|| text(Language::English, message, plural(Language::English, n)))
        .unwrap_or_default();
    pattern
        .replace("{n}", &n.to_string())
        .replace("{m}", &m.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_message_has_english_and_every_language_falls_back() {
        for message in Message::ALL {
            assert!(!get(Language::English, message).is_empty(), "{message:?}");
            for language in Language::ALL {
                assert!(
                    !get(language, message).is_empty(),
                    "{language:?} {message:?}"
                );
            }
        }
        // Arabic has no own word for the Shields brand: English stays.
        assert_eq!(get(Language::Arabic, Message::Shields), "Shields");
    }

    #[test]
    fn plurals_follow_cldr_categories() {
        use Plural::*;
        let ar: Vec<Plural> = [0, 1, 2, 3, 10, 11, 99, 100, 102, 111]
            .into_iter()
            .map(|n| plural(Language::Arabic, n))
            .collect();
        assert_eq!(
            ar,
            [Zero, One, Two, Few, Few, Many, Many, Other, Other, Many]
        );
        assert_eq!(plural(Language::English, 1), One);
        assert_eq!(plural(Language::English, 0), Other);
        assert_eq!(plural(Language::Hebrew, 2), Two);
        assert_eq!(
            format(Language::English, Message::Blocked, 3, 0),
            "3 blocked"
        );
        assert_eq!(format(Language::German, Message::MatchOf, 2, 5), "2 von 5");
        assert_eq!(
            format(Language::Arabic, Message::Blocked, 1, 0),
            "طلب واحد محظور"
        );
        assert_eq!(
            format(Language::Arabic, Message::Blocked, 5, 0),
            "5 طلبات محظورة"
        );
    }

    #[test]
    fn tags_choose_languages_and_directions() {
        assert_eq!(Language::from_tag("de-AT"), Language::German);
        assert_eq!(Language::from_tag("iw"), Language::Hebrew);
        assert_eq!(Language::from_tag("fr"), Language::English);
        assert_eq!(Language::from_tag(""), Language::English);
        assert!(Language::from_tag("ar-EG").rtl());
        assert!(!Language::German.rtl());
    }
}
