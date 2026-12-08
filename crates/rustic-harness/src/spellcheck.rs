//! Built-in safe-Rust spell checker for editable text fields (`features.spellcheck`).
//!
//! Provides:
//! - Embedded core English dictionary + regular inflection recognition
//!   (`-s`, `-es`, `-ed`, `-ing`, `-er`, `-est`, `-ly`)
//! - Per-profile custom user dictionary (`add_word`, `remove_word`, text
//!   serialization)
//! - Word boundary tokenization skipping URLs, emails, digits, and acronyms
//! - Damerau-Levenshtein (optimal string alignment, distance $\le 2$)
//!   correction suggestion ranking
//! - HTML `spellcheck` attribute resolution (`true`/`false`/inherit) and
//!   single-step misspelled word replacement.

use std::collections::BTreeSet;

/// Maximum custom words persisted per user profile.
pub const MAX_CUSTOM_WORDS: usize = 8192;
/// Maximum suggestions returned for a single misspelled word.
pub const MAX_SUGGESTIONS: usize = 5;

/// A misspelled word span found in an editable text buffer.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Misspelling {
    /// Byte offset start in the UTF-8 source text.
    pub byte_start: usize,
    /// Byte offset end (exclusive) in the UTF-8 source text.
    pub byte_end: usize,
    /// UTF-16 code-unit start offset (for DOM/Selection alignment).
    pub utf16_start: usize,
    /// UTF-16 code-unit end offset (exclusive).
    pub utf16_end: usize,
    /// The misspelled token verbatim.
    pub word: String,
    /// Ranked correction candidates (closest edit distance first).
    pub suggestions: Vec<String>,
}

/// Resolve the effective HTML `spellcheck` state for an element given its own
/// attribute (`Some("true" | "" | "false")`) and inherited parent state.
pub fn html_spellcheck_enabled(attr: Option<&str>, parent_enabled: bool) -> bool {
    match attr {
        Some(v) if v.eq_ignore_ascii_case("false") => false,
        Some(v) if v.is_empty() || v.eq_ignore_ascii_case("true") => true,
        _ => parent_enabled,
    }
}

/// Safe-Rust spell checker with built-in + custom user dictionary.
#[derive(Clone, Debug)]
pub struct SpellChecker {
    built_in: BTreeSet<&'static str>,
    custom: BTreeSet<String>,
}

impl Default for SpellChecker {
    fn default() -> Self {
        Self::new()
    }
}

impl SpellChecker {
    /// Create a spell checker preloaded with the embedded English dictionary.
    pub fn new() -> Self {
        let built_in: BTreeSet<&'static str> =
            CORE_ENGLISH_WORDS.split_ascii_whitespace().collect();
        Self {
            built_in,
            custom: BTreeSet::new(),
        }
    }

    /// Add a word to the user's personal dictionary.
    pub fn add_word(&mut self, word: &str) -> bool {
        let norm = word.trim().to_ascii_lowercase();
        if norm.is_empty() || norm.len() > 64 || self.custom.len() >= MAX_CUSTOM_WORDS {
            return false;
        }
        self.custom.insert(norm)
    }

    /// Remove a word from the user's personal dictionary.
    pub fn remove_word(&mut self, word: &str) -> bool {
        self.custom.remove(&word.trim().to_ascii_lowercase())
    }

    /// Words currently in the user's personal dictionary.
    pub fn custom_words(&self) -> &BTreeSet<String> {
        &self.custom
    }

    /// Check whether a single word is spelled correctly (or is a known
    /// contraction / regular inflection / custom word).
    pub fn is_correct(&self, word: &str) -> bool {
        if word.len() <= 1 || word.chars().any(|c| c.is_ascii_digit()) {
            return true;
        }
        // All-uppercase acronyms (e.g. "HTML", "TLS", "HTTP").
        if word.len() <= 6 && word.chars().all(|c| c.is_ascii_uppercase()) {
            return true;
        }
        let lower = word.to_ascii_lowercase();
        if self.contains_root(&lower) {
            return true;
        }
        // Contraction base (e.g. "don't", "browser's", "it's").
        if let Some((stem, suffix)) = lower.split_once('\'') {
            if matches!(suffix, "s" | "t" | "re" | "ve" | "ll" | "d" | "m")
                && (self.contains_root(stem)
                    || matches!(
                        stem,
                        "don"
                            | "doesn"
                            | "didn"
                            | "won"
                            | "can"
                            | "isn"
                            | "aren"
                            | "wasn"
                            | "weren"
                            | "haven"
                            | "hasn"
                            | "couldn"
                            | "wouldn"
                            | "shouldn"
                    ))
            {
                return true;
            }
        }
        // Regular English inflections.
        for suffix in ["ing", "ed", "es", "er", "est", "ly", "s"] {
            if let Some(stem) = lower.strip_suffix(suffix) {
                if stem.len() >= 2 && self.contains_root(stem) {
                    return true;
                }
                if matches!(suffix, "ing" | "ed" | "er" | "est") && stem.len() >= 2 {
                    // Silent-e restoration (making -> make, typed -> type).
                    let with_e = format!("{stem}e");
                    if self.contains_root(&with_e) {
                        return true;
                    }
                    // Doubled consonant reduction (running -> run, stopped -> stop).
                    let bytes = stem.as_bytes();
                    if bytes.len() >= 3
                        && bytes[bytes.len() - 1] == bytes[bytes.len() - 2]
                        && self.contains_root(&stem[..stem.len() - 1])
                    {
                        return true;
                    }
                }
                if suffix == "es" && stem.ends_with('i') && stem.len() >= 2 {
                    let with_y = format!("{}y", &stem[..stem.len() - 1]);
                    if self.contains_root(&with_y) {
                        return true;
                    }
                }
            }
        }
        false
    }

    fn contains_root(&self, lower: &str) -> bool {
        self.built_in.contains(lower) || self.custom.contains(lower)
    }

    /// Return up to [`MAX_SUGGESTIONS`] ranked correction candidates for `word`.
    pub fn suggest(&self, word: &str) -> Vec<String> {
        let lower = word.to_ascii_lowercase();
        let target_len = lower.chars().count();
        let preserve_cap = word.chars().next().is_some_and(|c| c.is_ascii_uppercase());
        let mut ranked: Vec<(usize, String)> = Vec::new();

        for candidate in self
            .built_in
            .iter()
            .copied()
            .chain(self.custom.iter().map(String::as_str))
        {
            let cand_len = candidate.chars().count();
            if cand_len.abs_diff(target_len) > 2 {
                continue;
            }
            let dist = damerau_levenshtein(&lower, candidate);
            if dist <= 2 {
                let formatted = if preserve_cap {
                    capitalize_first(candidate)
                } else {
                    candidate.to_owned()
                };
                ranked.push((dist, formatted));
            }
        }

        ranked.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        ranked.dedup_by(|a, b| a.1 == b.1);
        ranked
            .into_iter()
            .take(MAX_SUGGESTIONS)
            .map(|(_, w)| w)
            .collect()
    }

    /// Scan an editable text buffer and return all misspelled spans with
    /// suggestions. Skips URLs (`http://`, `https://`, `www.`) and email
    /// tokens (`user@host`).
    pub fn check_text(&self, text: &str) -> Vec<Misspelling> {
        let mut results = Vec::new();
        let mut byte_idx = 0usize;
        let mut utf16_idx = 0usize;

        for raw_chunk in split_with_offsets(text) {
            let chunk = raw_chunk.text;
            let chunk_byte_start = raw_chunk.byte_start;
            let chunk_utf16_start = raw_chunk.utf16_start;
            let _ = (byte_idx, utf16_idx);
            byte_idx = chunk_byte_start + chunk.len();
            utf16_idx = chunk_utf16_start + chunk.encode_utf16().count();

            // Skip URLs and email addresses.
            if chunk.contains("://") || chunk.contains('@') || chunk.starts_with("www.") {
                continue;
            }
            // Extract inner alphabetic/apostrophe tokens from the whitespace chunk.
            let mut local_u16 = 0usize;
            let mut chars = chunk.char_indices().peekable();
            while let Some((ci, ch)) = chars.next() {
                if !ch.is_ascii_alphabetic() {
                    local_u16 += ch.len_utf16();
                    continue;
                }
                let tok_b_start = ci;
                let tok_u16_start = local_u16;
                let mut tok_b_end = ci + ch.len_utf8();
                let mut tok_u16_end = local_u16 + ch.len_utf16();
                while let Some(&(ni, nch)) = chars.peek() {
                    if nch.is_ascii_alphabetic() || nch == '\'' {
                        chars.next();
                        tok_b_end = ni + nch.len_utf8();
                        tok_u16_end += nch.len_utf16();
                    } else {
                        break;
                    }
                }
                local_u16 = tok_u16_end;
                let raw_tok = &chunk[tok_b_start..tok_b_end];
                let trimmed = raw_tok.trim_matches('\'');
                if trimmed.is_empty() {
                    continue;
                }
                let lead_trim = raw_tok.len() - raw_tok.trim_start_matches('\'').len();
                let trail_trim = raw_tok.len() - raw_tok.trim_end_matches('\'').len();
                if !self.is_correct(trimmed) {
                    results.push(Misspelling {
                        byte_start: chunk_byte_start + tok_b_start + lead_trim,
                        byte_end: chunk_byte_start + tok_b_end - trail_trim,
                        utf16_start: chunk_utf16_start + tok_u16_start + lead_trim,
                        utf16_end: chunk_utf16_start + tok_u16_end - trail_trim,
                        word: trimmed.to_owned(),
                        suggestions: self.suggest(trimmed),
                    });
                }
            }
        }
        results
    }

    /// Replace a [`Misspelling`] span in `text` with `replacement`.
    pub fn replace_misspelling(
        text: &str,
        misspelling: &Misspelling,
        replacement: &str,
    ) -> Option<String> {
        if misspelling.byte_start > misspelling.byte_end || misspelling.byte_end > text.len() {
            return None;
        }
        let mut out = String::with_capacity(
            text.len() - (misspelling.byte_end - misspelling.byte_start) + replacement.len(),
        );
        out.push_str(&text[..misspelling.byte_start]);
        out.push_str(replacement);
        out.push_str(&text[misspelling.byte_end..]);
        Some(out)
    }
}

struct ChunkSlice<'a> {
    text: &'a str,
    byte_start: usize,
    utf16_start: usize,
}

fn split_with_offsets(text: &str) -> Vec<ChunkSlice<'_>> {
    let mut out = Vec::new();
    let mut in_word = false;
    let mut start_b = 0usize;
    let mut start_u16 = 0usize;
    let mut u16_pos = 0usize;
    for (b, ch) in text.char_indices() {
        if ch.is_whitespace() {
            if in_word {
                out.push(ChunkSlice {
                    text: &text[start_b..b],
                    byte_start: start_b,
                    utf16_start: start_u16,
                });
                in_word = false;
            }
        } else if !in_word {
            start_b = b;
            start_u16 = u16_pos;
            in_word = true;
        }
        u16_pos += ch.len_utf16();
    }
    if in_word {
        out.push(ChunkSlice {
            text: &text[start_b..],
            byte_start: start_b,
            utf16_start: start_u16,
        });
    }
    out
}

fn capitalize_first(word: &str) -> String {
    let mut chars = word.chars();
    match chars.next() {
        Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
        None => String::new(),
    }
}

/// Optimal string alignment (restricted Damerau-Levenshtein) distance.
fn damerau_levenshtein(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let (m, n) = (a.len(), b.len());
    let mut dp = vec![vec![0usize; n + 1]; m + 1];
    for (i, row) in dp.iter_mut().enumerate().take(m + 1) {
        row[0] = i;
    }
    for (j, slot) in dp[0].iter_mut().enumerate().take(n + 1) {
        *slot = j;
    }
    for i in 1..=m {
        for j in 1..=n {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            let mut best = (dp[i - 1][j] + 1)
                .min(dp[i][j - 1] + 1)
                .min(dp[i - 1][j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                best = best.min(dp[i - 2][j - 2] + 1);
            }
            dp[i][j] = best;
        }
    }
    dp[m][n]
}

/// Compact embedded everyday English dictionary (web, UI, communication, prose).
const CORE_ENGLISH_WORDS: &str = "\
a about above access account across action add address admin after again against age agree \
ahead air all allow almost alone along already also always am among an and another answer any \
anyone anything appear apple apply app area argue around arrive art article artist as ask \
assume at attack audio author auto available avoid away back bad bag balance ball bank bar \
base basic basis be bear beat beautiful because become bed before begin behind believe below \
best better between beyond big bill billion bit black block blog blood blue board body book \
bookmark boolean border both bottom box boy break bring broad brother browser budget build \
building burn business busy but button buy by byte cache call camera can cancel cancer \
candidate capital car card care career carry case cash cast catch category cause cell center \
central century certain certificate chair challenge chance change channel chapter character \
charge chart check child choice choose church cipher circle citizen city claim class clean \
clear click client close cloud club coach coast code coffee cold collect color column come \
comment common community company compare complete computer concern condition conference \
confirm connect consider console consumer contain content context continue control cookie \
cool copy core corner corporate cost could council count country couple course court cover \
create credit crime cross crowd crypto cultural culture cup current cursor custom customer \
cut cycle daily damage dance danger dark data database date daughter day dead deal dealer \
death debate decade decide decision deep default defense degree delay delete deliver demand \
democratic describe design despite detail detect determine develop device dialog dictionary \
die difference different difficult digest dinner direct direction director directory dirty \
disable discard discover discuss disease disk display distance divide do doctor document dog \
domain done door double down download draft drag draw dream dress drink drive drop drug dry \
due during each early earn earth east easy eat economic economy edge edit editor education \
effect effective effort eight either election element else email embed empty enable encrypt \
end energy engine enjoy enough enter entire entry environment equal error escape especially \
establish even evening event ever every everybody everyone everything evidence exact \
example exceed excellent except exchange execute exercise exist expand expect experience \
expert explain export expose extend extension external extra eye face fact factor fail fair \
fall false family famous far farm fast father fault favorite fear feature federal feed feel \
feeling few field fight figure file fill film final finally finance financial find fine \
finger finish fire firm first fish five fix flag flat flex flight floor flow flower fly \
focus folder follow font food foot football for force foreign forest forget form formal \
format former forward found four frame free friend from front fruit full function fund \
future gain game garden gas gate gather general generation get girl give glass global go \
goal god gold good government grant graphic grass great green grid ground group grow growth \
guard guess guest guide gun guy habit hair half hall hand handle hang happen happy hard hat \
have he head health hear heart heat heavy height hello help her here hero herself hide high \
highlight hill him himself his history hit hold hole home hope horse hospital host hot hotel \
hour house how however huge human hundred hungry hunt hurry husband icon idea ideal identify \
identity if ignore image imagine impact important import impossible improve in include \
income increase indeed index indicate individual industry info information initial input \
insert inspect install instance instead institution interest internal internet into \
introduce invest invite involve iron is island issue it item its itself job join joint \
journal journey joy judge jump just keep key keyboard kid kill kind king kitchen knee knife \
know knowledge label labor lack lady land language large last late later laugh launch law \
lawyer lay layer layout lead leader leaf learn least leave left leg legal less let letter \
level library license lie life lift light like likely limit line link list listen little \
live load local location lock log logic login long look loop loose lose loss lot loud love \
low lower luck lunch machine magazine magic mail main maintain major majority make male man \
manage manager manner many map margin mark market marriage marry mask master match material \
math matter may maybe me meal mean measure media medical meet meeting member memory menu \
mention message metal method middle might military milk million mind mine minute mirror \
miss mission mistake mix mobile mode model modern moment money monitor month mood moon more \
morning most mother motion motor mount mountain mouse mouth move movement movie much music \
must mutual my myself name nation national native natural nature near nearly necessary neck \
need negative negotiate neighbor neither network neutral never new news newspaper next nice \
night nine no nobody nod noise none nor normal north nose not note nothing notice notify \
now number object observe obtain obvious occasion occur ocean odd of off offer office \
officer official often oh oil ok okay old on once one online only onto open operate \
operation opinion option or orange order ordinary organ organization origin original other \
others otherwise ought our ourselves out outcome outside over overall own owner pack package \
page pain paint pair panel paper parent park part particular partner party pass passage \
password past paste path patient pattern pause pay payment peace peak pen people per percent \
perfect perform performance perhaps period permission permit person personal phone photo \
phrase physical pick picture piece pin pink pipe pitch place plain plan plane planet plant \
plate platform play player please pleasure plenty plot plus pocket poem point policy \
political politics poll pool poor pop popular population popup port portion position \
positive possible post poster pot potential pound pour power practical practice praise pray \
predict prefer prepare presence present preserve press pressure pretty prevent previous \
price pride primary prime print prior priority privacy private prize probably problem \
process produce product production profile profit program progress project promise promote \
prompt proof proper property protect protection protest prove provide provider proxy public \
publish pull pump punch pupil purchase pure purple purpose push put quality quantum quarter \
queen query question quick quiet quit quite quote race radio rail rain raise random range \
rank rapid rare rate rather ratio raw reach react read reader ready real realize really \
reason receive recent recognize recommend record recover recovery red reduce refer reference \
reflect reform refresh refuse regard region register regular reject relate relation \
relationship relative relax release relevant reliable relief religion reload remain remember \
remind remote remove rename render repair repeat replace reply report represent republic \
request require research reserve resident resist resolve resource respect respond response \
rest restaurant restore restrict result resume retain retire return reveal revenue review \
revise revoke revolution reward rhythm rich rid ride right ring rise risk river road rock \
role roll roof room root rope rough round route routine row royal rub rubber rule run rural \
rush rustic sad safe safety sail sake salad salary sale salt same sample sandbox sand \
satisfy save say scale scan scene schedule scheme school science scope score screen script \
scroll sea seal search season seat second secret section secure security see seed seek seem \
segment select selection self sell send senior sense sensitive sentence separate sequence \
series serious serve server service session set setting settle seven several severe sex \
shade shadow shake shall shallow shame shape share sharp she sheet shelf shell shelter \
shield shift shine ship shirt shock shoe shoot shop shore short shot should shoulder shout \
show shower shut sick side sight sign signal signature silence silent silk silver similar \
simple simply since sing single sink sir sister sit site situation six size skill skin sky \
sleep slice slide slight slip slow small smart smell smile smoke smooth snap snow so soap \
social society sock socket soft software soil solar soldier solid solution solve some \
somebody somehow someone something sometimes somewhat somewhere son song soon sorry sort \
soul sound soup source south space spare speak speaker special species specific speech speed \
spell spend sphere spin spirit split sponsor sport spot spread spring square stable stack \
staff stage stair stake stamp stand standard star stare start state statement station \
statistics status stay steady steal steam steel steep stem step stick stiff still stock \
stomach stone stop storage store storm story straight strain strange stranger strategy \
stream street strength stress stretch strict strike string strip stroke strong structure \
struggle student studio study stuff style subject submit subscribe subset substance \
substitute subtle succeed success such sudden suffer sufficient sugar suggest suggestion \
suit suitable sum summary summer summit sun super supply support suppose sure surface \
surgery surprise surround survey survive suspect sustain swallow swear sweep sweet swim \
swing switch symbol symptom sync syntax system tab table tablet tackle tag tail take tale \
talent talk tall tank tap tape target task taste tax tea teach teacher team tear tech \
technical technique technology teen telephone tell temperature template temporary ten tend \
tender tennis tension tent term terminal terms terrible territory terror test text than \
thank that the theater their them theme themselves then theory therapy there therefore \
these they thick thin thing think third this thorough those though thought thousand thread \
threat three throat through throughout throw thumb thus ticket tide tie tight till time \
timer tiny tip tire tired title to today toe together token toilet tolerate tomorrow ton \
tone tongue tonight too tool tooth top topic total touch tough tour toward tower town toy \
trace track trade tradition traffic trail train transfer transform transition translate \
transport trap trash travel tray treat treatment tree trend trial triangle tribe trick trip \
troop trouble truck true truly trust truth try tube tune tunnel turn twelve twenty twice \
twin twist two type typical ugly ultimate unable uncle under undergo understand undertake \
undo uniform union unique unit unite universe university unknown unless unlike unlikely \
unlock until unusual up update upgrade upon upper upset urban urge us usage use used useful \
user usual utility vacation valid valley valuable value valve van variety various vary vast \
vault vector vegetable vehicle vendor venture verify version versus very vessel veteran via \
victim victory video view viewer village violate violence violet virtual virus visible \
vision visit visitor visual vital voice volume volunteer vote wage wait wake walk wall \
wander want war warm warn warning wash waste watch water wave way we weak wealth weapon \
wear weather web website wedding week weekend weekly weigh weight welcome welfare well \
west western wet what whatever wheel when whenever where whereas wherever whether which \
while whisper white who whoever whole whom whose why wide widespread widow wife wild will \
willing win wind window wine wing winner winter wipe wire wisdom wise wish with withdraw \
within without witness woman wonder wonderful wood wooden wool word work worker working \
world worry worse worst worth would wound wrap write writer written wrote wrong yard yeah year yellow \
yes yesterday yet yield you young your yours yourself youth zero zone zoom \
ate began begun bought broke broken brought built came caught chose chosen did done drank \
drawn drew driven drove eaten fell fallen felt flew flown forgot forgotten fought gave given \
gone grew grown had heard held hid hidden kept knew known left lost made meant met paid ran \
risen rose said sat saw seen sent shown spoke spoken spent stood taken taught threw thrown \
told took went were won wore worn";
