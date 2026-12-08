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

/// Every built-in browser page whose title and landmark label are translated.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum PageId {
    /// `rustic://settings`
    Settings,
    /// `rustic://history`
    History,
    /// `rustic://bookmarks`
    Bookmarks,
    /// `rustic://downloads`
    Downloads,
    /// `rustic://shields`
    Shields,
    /// Reader mode view.
    Reader,
    /// Built-in PDF viewer.
    PdfViewer,
    /// In-window Developer Tools.
    DevTools,
    /// First-run onboarding wizard.
    FirstRun,
    /// Crash reports review page.
    Crashes,
}

impl PageId {
    /// Every built-in page.
    pub const ALL: [Self; 10] = [
        Self::Settings,
        Self::History,
        Self::Bookmarks,
        Self::Downloads,
        Self::Shields,
        Self::Reader,
        Self::PdfViewer,
        Self::DevTools,
        Self::FirstRun,
        Self::Crashes,
    ];
}

/// Localized page heading / landmark title for `page` in `language`.
#[must_use]
pub const fn page_label(language: Language, page: PageId) -> &'static str {
    use Language::*;
    use PageId::*;
    match (language, page) {
        (English, Settings) => "Settings",
        (English, History) => "History",
        (English, Bookmarks) => "Bookmarks",
        (English, Downloads) => "Downloads",
        (English, Shields) => "Shields",
        (English, Reader) => "Reader view",
        (English, PdfViewer) => "PDF viewer",
        (English, DevTools) => "Developer tools",
        (English, FirstRun) => "Welcome to Rustic",
        (English, Crashes) => "Crash reports",

        (German, Settings) => "Einstellungen",
        (German, History) => "Verlauf",
        (German, Bookmarks) => "Lesezeichen",
        (German, Downloads) => "Downloads",
        (German, Shields) => "Shields",
        (German, Reader) => "Leseansicht",
        (German, PdfViewer) => "PDF-Betrachter",
        (German, DevTools) => "Entwicklerwerkzeuge",
        (German, FirstRun) => "Willkommen bei Rustic",
        (German, Crashes) => "Absturzberichte",

        (Arabic, Settings) => "الإعدادات",
        (Arabic, History) => "السجل",
        (Arabic, Bookmarks) => "الإشارات المرجعية",
        (Arabic, Downloads) => "التنزيلات",
        (Arabic, Shields) => "الدروع",
        (Arabic, Reader) => "وضع القراءة",
        (Arabic, PdfViewer) => "عارض PDF",
        (Arabic, DevTools) => "أدوات المطور",
        (Arabic, FirstRun) => "مرحبًا بك في Rustic",
        (Arabic, Crashes) => "تقارير الأعطال",

        (Hebrew, Settings) => "הגדרות",
        (Hebrew, History) => "היסטוריה",
        (Hebrew, Bookmarks) => "סימניות",
        (Hebrew, Downloads) => "הורדות",
        (Hebrew, Shields) => "מגנים",
        (Hebrew, Reader) => "תצוגת קריאה",
        (Hebrew, PdfViewer) => "מציג PDF",
        (Hebrew, DevTools) => "כלי מפתחים",
        (Hebrew, FirstRun) => "ברוכים הבאים ל-Rustic",
        (Hebrew, Crashes) => "דוחות קריסה",
    }
}

/// Every strip and toolbar tooltip translated across shipped languages.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum Tooltip {
    /// Navigate back.
    Back,
    /// Navigate forward.
    Forward,
    /// Reload page.
    Reload,
    /// Stop loading.
    Stop,
    /// Open home page.
    Home,
    /// Open new tab.
    NewTab,
    /// Close active tab.
    CloseTab,
    /// Toggle bookmark star.
    BookmarkPage,
    /// Find text in page.
    FindInPage,
    /// Zoom in.
    ZoomIn,
    /// Zoom out.
    ZoomOut,
    /// Reset zoom to 100%.
    ResetZoom,
    /// Open browser menu.
    OpenMenu,
    /// Open Shields panel.
    OpenShields,
    /// Open Developer Tools.
    OpenDevTools,
}

impl Tooltip {
    /// Every tooltip.
    pub const ALL: [Self; 15] = [
        Self::Back,
        Self::Forward,
        Self::Reload,
        Self::Stop,
        Self::Home,
        Self::NewTab,
        Self::CloseTab,
        Self::BookmarkPage,
        Self::FindInPage,
        Self::ZoomIn,
        Self::ZoomOut,
        Self::ResetZoom,
        Self::OpenMenu,
        Self::OpenShields,
        Self::OpenDevTools,
    ];
}

/// Localized tooltip text for `tip` in `language`.
#[must_use]
pub const fn tooltip(language: Language, tip: Tooltip) -> &'static str {
    use Language::*;
    use Tooltip::*;
    match (language, tip) {
        (English, Back) => "Back",
        (English, Forward) => "Forward",
        (English, Reload) => "Reload",
        (English, Stop) => "Stop loading",
        (English, Home) => "Home",
        (English, NewTab) => "New tab",
        (English, CloseTab) => "Close tab",
        (English, BookmarkPage) => "Bookmark this page",
        (English, FindInPage) => "Find in page",
        (English, ZoomIn) => "Zoom in",
        (English, ZoomOut) => "Zoom out",
        (English, ResetZoom) => "Reset zoom",
        (English, OpenMenu) => "Open menu",
        (English, OpenShields) => "Shields and site protection",
        (English, OpenDevTools) => "Developer tools",

        (German, Back) => "Zurück",
        (German, Forward) => "Vorwärts",
        (German, Reload) => "Neu laden",
        (German, Stop) => "Laden stoppen",
        (German, Home) => "Startseite",
        (German, NewTab) => "Neuer Tab",
        (German, CloseTab) => "Tab schließen",
        (German, BookmarkPage) => "Seite als Lesezeichen speichern",
        (German, FindInPage) => "Auf Seite suchen",
        (German, ZoomIn) => "Vergrößern",
        (German, ZoomOut) => "Verkleinern",
        (German, ResetZoom) => "Zoom zurücksetzen",
        (German, OpenMenu) => "Menü öffnen",
        (German, OpenShields) => "Shields und Seitenschutz",
        (German, OpenDevTools) => "Entwicklerwerkzeuge",

        (Arabic, Back) => "رجوع",
        (Arabic, Forward) => "إلى الأمام",
        (Arabic, Reload) => "إعادة التحميل",
        (Arabic, Stop) => "إيقاف التحميل",
        (Arabic, Home) => "الصفحة الرئيسية",
        (Arabic, NewTab) => "علامة تبويب جديدة",
        (Arabic, CloseTab) => "إغلاق علامة التبويب",
        (Arabic, BookmarkPage) => "إضافة الصفحة إلى الإشارات",
        (Arabic, FindInPage) => "بحث في الصفحة",
        (Arabic, ZoomIn) => "تكبير",
        (Arabic, ZoomOut) => "تصغير",
        (Arabic, ResetZoom) => "إعادة ضبط التكبير",
        (Arabic, OpenMenu) => "فتح القائمة",
        (Arabic, OpenShields) => "الدروع وحماية الموقع",
        (Arabic, OpenDevTools) => "أدوات المطور",

        (Hebrew, Back) => "אחורה",
        (Hebrew, Forward) => "קדימה",
        (Hebrew, Reload) => "טעינה מחדש",
        (Hebrew, Stop) => "עצור טעינה",
        (Hebrew, Home) => "דף הבית",
        (Hebrew, NewTab) => "כרטיסייה חדשה",
        (Hebrew, CloseTab) => "סגור כרטיסייה",
        (Hebrew, BookmarkPage) => "שמור דף בסימניות",
        (Hebrew, FindInPage) => "חיפוש בדף",
        (Hebrew, ZoomIn) => "הגדל תצוגה",
        (Hebrew, ZoomOut) => "הקטן תצוגה",
        (Hebrew, ResetZoom) => "אפס תצוגה",
        (Hebrew, OpenMenu) => "פתח תפריט",
        (Hebrew, OpenShields) => "מגנים והגנת אתר",
        (Hebrew, OpenDevTools) => "כלי מפתחים",
    }
}

/// Localized label for every setting key in [`crate::settings::SCHEMA`].
#[must_use]
pub fn setting_label(language: Language, key: &str) -> Option<&'static str> {
    use Language::*;
    let entry: (&'static str, &'static str, &'static str, &'static str) = match key {
        "appearance.theme" => ("Theme", "Design", "المظهر", "ערכת נושא"),
        "appearance.ui_scale" => (
            "Interface size",
            "Oberflächengröße",
            "حجم الواجهة",
            "גודל ממשק",
        ),
        "appearance.bookmarks_bar" => (
            "Show bookmarks bar",
            "Lesezeichenleiste anzeigen",
            "إظهار شريط الإشارات",
            "הצג סרגל סימניות",
        ),
        "appearance.home_button" => (
            "Show home button",
            "Startseite-Schaltfläche anzeigen",
            "إظهار زر الصفحة الرئيسية",
            "הצג כפתור דף הבית",
        ),
        "startup.open" => (
            "When Rustic starts",
            "Beim Start von Rustic",
            "عند بدء تشغيل Rustic",
            "בעת הפעלת Rustic",
        ),
        "startup.home_page" => ("Home page", "Startseite", "الصفحة الرئيسية", "דף הבית"),
        "search.engine" => ("Search engine", "Suchmaschine", "محرك البحث", "מנוע חיפוש"),
        "search.remote_suggestions" => (
            "Suggestions from your search engine",
            "Vorschläge der Suchmaschine",
            "اقتراحات محرك البحث",
            "הצעות ממנוע החיפוש",
        ),
        "search.local_suggestions" => (
            "Suggestions from this device",
            "Vorschläge von diesem Gerät",
            "اقتراحات من هذا الجهاز",
            "הצעות ממכשיר זה",
        ),
        "privacy.https_only" => (
            "Always use secure connections",
            "Immer sichere Verbindungen verwenden",
            "استخدام اتصالات آمنة دائمًا",
            "השתמש תמיד בחיבורים מאובטחים",
        ),
        "privacy.third_party_cookies" => (
            "Third-party cookies",
            "Drittanbieter-Cookies",
            "ملفات تعريف الارتباط للجهات الخارجية",
            "עוגיות צד שלישי",
        ),
        "privacy.fingerprinting" => (
            "Fingerprinting protection",
            "Schutz vor Fingerprinting",
            "الحماية من التتبع بالبصمة",
            "הגנה מפני טביעת אצבע",
        ),
        "privacy.global_privacy_control" => (
            "Send Global Privacy Control",
            "Global Privacy Control senden",
            "إرسال إشارة الخصوصية العالمية",
            "שלח אות פרטיות עולמי",
        ),
        "privacy.clear_on_exit" => (
            "Clear browsing data on exit",
            "Browserdaten beim Beenden löschen",
            "مسح بيانات التصفح عند الإغلاق",
            "נקה נתוני גלישה ביציאה",
        ),
        "shields.blocking" => (
            "Block ads and trackers",
            "Werbung und Tracker blockieren",
            "حظر الإعلانات والمتعقبات",
            "חסום פרסומות ועוקבים",
        ),
        "shields.block_scripts" => (
            "Block scripts",
            "Skripte blockieren",
            "حظر البرامج النصية",
            "חסום סקריפטים",
        ),
        "permissions.camera" => ("Camera", "Kamera", "الكاميرا", "מצלמה"),
        "permissions.microphone" => ("Microphone", "Mikrofon", "الميكروفون", "מיקרופון"),
        "permissions.location" => ("Location", "Standort", "الموقع الجغرافي", "מיקום"),
        "permissions.notifications" => {
            ("Notifications", "Benachrichtigungen", "الإشعارات", "התראות")
        }
        "permissions.auto_revoke_days" => (
            "Remove permissions from unused sites",
            "Berechtigungen ungenutzter Websites entfernen",
            "إزالة الأذونات من المواقع غير المستخدمة",
            "הסר הרשאות מאתרים שאינם בשימוש",
        ),
        "downloads.ask_where" => (
            "Ask where to save each file",
            "Vor dem Speichern jeder Datei fragen",
            "السؤال عن مكان حفظ كل ملف",
            "שאל היכן לשמור כל קובץ",
        ),
        "downloads.directory" => (
            "Download folder",
            "Download-Ordner",
            "مجلد التنزيلات",
            "תיקיית הורדות",
        ),
        "tabs.live_pages" => (
            "Tabs kept running",
            "Aktiv gehaltene Tabs",
            "علامات التبويب النشطة",
            "כרטיסיות פעילות ברקע",
        ),
        "tabs.close_window_with_last_tab" => (
            "Close the window with its last tab",
            "Fenster mit dem letzten Tab schließen",
            "إغلاق النافذة مع آخر علامة تبويب",
            "סגור חלון עם הכרטיסייה האחרונה",
        ),
        "accessibility.reduced_motion" => (
            "Reduce motion",
            "Bewegungen reduzieren",
            "تقليل الحركة",
            "הפחת תנועה",
        ),
        "accessibility.always_show_focus" => (
            "Always show focus rings",
            "Fokusrahmen immer anzeigen",
            "إظهار مؤشر التركيز دائمًا",
            "הצג תמיד טבעות מיקוד",
        ),
        "accessibility.minimum_font_size" => (
            "Minimum font size",
            "Minimale Schriftgröße",
            "الحد الأدنى لحجم الخط",
            "גודל גופן מינימלי",
        ),
        "accessibility.caret_browsing" => (
            "Navigate pages with a text cursor",
            "Seiten mit Textcursor navigieren",
            "التنقل في الصفحات بمؤشر النص",
            "נווט בדפים עם סמן טקסט",
        ),
        "languages.interface" => (
            "Interface language",
            "Oberflächensprache",
            "لغة الواجهة",
            "שפת הממשק",
        ),
        "languages.content" => (
            "Preferred page languages",
            "Bevorzugte Seitensprachen",
            "لغات الصفحات المفضلة",
            "שפות דף מועדפות",
        ),
        "advanced.gpu" => (
            "Use the graphics processor",
            "Grafikprozessor verwenden",
            "استخدام معالج الرسومات",
            "השתמש במעבד הגרפי",
        ),
        "advanced.devtools" => (
            "Developer tools",
            "Entwicklerwerkzeuge",
            "أدوات المطور",
            "כלי מפתחים",
        ),
        _ => return None,
    };
    Some(match language {
        English => entry.0,
        German => entry.1,
        Arabic => entry.2,
        Hebrew => entry.3,
    })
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
