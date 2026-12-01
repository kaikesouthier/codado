//! Fitting a query to an engine, without a model call.
//!
//! Engines have limits (DeepSeek refuses more than 128 characters) and long sentences do badly even
//! under them (Google returned nothing for a pasted 365-character panic). [`reduce`] keeps what a
//! search engine can use: operators, quoted phrases and identifiers first, then the longer words,
//! dropping filler. It is deterministic, so the same query always goes out the same way.

/// The most an engine takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct QueryLimit {
    pub chars: usize,
    pub words: usize,
}

/// What a long query is reduced to when an engine found nothing useful for it.
pub(super) const FOCUSED: QueryLimit = QueryLimit { chars: 100, words: 10 };

const FILLER: &[&str] = &[
    "a", "about", "after", "again", "all", "also", "am", "an", "and", "any", "are", "as", "at", "be", "because", "been", "being", "best",
    "between", "both", "but", "by", "can", "could", "did", "do", "does", "doing", "each", "either", "even", "every", "few", "for", "from",
    "get", "gets", "getting", "got", "had", "has", "have", "having", "how", "i", "if", "in", "into", "is", "it", "its", "just", "like",
    "make", "many", "may", "me", "might", "more", "most", "much", "must", "my", "need", "needs", "no", "not", "of", "on", "one", "only",
    "or", "other", "our", "out", "over", "per", "please", "recommended", "same", "several", "should", "so", "some", "such", "than", "that",
    "the", "their", "them", "then", "there", "these", "they", "this", "those", "through", "to", "too", "try", "trying", "us", "use", "used",
    "using", "very", "want", "wants", "was", "way", "we", "were", "what", "when", "whenever", "where", "whether", "which", "while", "who",
    "why", "will", "with", "without", "would", "you", "your",
];

/// Words pasted errors are full of, which every error has: dropped only when a query must shrink, and
/// still counted when judging whether a result is about the query.
const GENERIC: &[&str] = &["call", "called", "calling", "code", "correct", "err", "error", "errors", "panicked", "problem", "thread", "value", "values"];

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Rank {
    Operator,
    Phrase,
    Identifier,
    Word,
    Filler,
}

#[derive(Clone, Debug)]
struct Token {
    text: String,
    rank: Rank,
}

fn is_filler(word: &str) -> bool {
    let lower = word.to_lowercase();
    FILLER.contains(&lower.as_str()) || GENERIC.contains(&lower.as_str()) || !word.chars().any(char::is_alphabetic)
}

fn is_operator(t: &str) -> bool {
    let bare = t.strip_prefix('-').unwrap_or(t);
    ["site:", "lang:", "after:", "before:", "filetype:"].iter().any(|p| bare.starts_with(p))
        || (t.starts_with('-') && t.chars().nth(1).is_some_and(char::is_alphanumeric))
}

/// A word that names something: `tokio::spawn`, `busy_timeout`, `E0277`, `DatabaseBusy`, `OpenAI`,
/// and a capitalized word that does not open the text (`Rust`).
fn is_identifier(word: &str, first: bool) -> bool {
    let inner: String = word.chars().skip(1).collect();
    word.contains(['_', '.', '/', '-', '#', '+'])
        || word.contains("::")
        || word.chars().any(|c| c.is_ascii_digit())
        || inner.chars().any(char::is_uppercase)
        || (!first && word.chars().next().is_some_and(char::is_uppercase))
}

/// Punctuation that glues words to code in pasted text, none of which helps a search.
fn is_separator(c: char) -> bool {
    c.is_whitespace() || matches!(c, '(' | ')' | '{' | '}' | '[' | ']' | '<' | '>' | ',' | ';' | '=' | '|' | '`')
}

fn trim_word(w: &str) -> &str {
    w.trim_matches(|c: char| matches!(c, '\'' | ':' | '!' | '?' | '.' | '*' | '"' | '\\'))
}

fn tokens(q: &str) -> Vec<Token> {
    let mut out = Vec::new();
    let mut plain = String::new();
    let mut rest = q;
    loop {
        // A phrase needs its closing quote; a lone quote is just punctuation.
        let phrase = rest.find('"').and_then(|open| rest[open + 1..].find('"').map(|len| (open, open + 1 + len)));
        let upto = phrase.map_or(rest.len(), |(open, _)| open);
        plain.push_str(&rest[..upto]);
        words_into(&plain, &mut out);
        plain.clear();
        let Some((open, close)) = phrase else { break };
        let inner = rest[open + 1..close].trim();
        if !inner.is_empty() {
            out.push(Token { text: format!("\"{inner}\""), rank: Rank::Phrase });
        }
        rest = &rest[close + 1..];
    }
    out
}

fn words_into(text: &str, out: &mut Vec<Token>) {
    for raw in text.split_whitespace().flat_map(|w| if is_operator(w) { vec![w] } else { w.split(is_separator).collect() }) {
        if is_operator(raw) {
            out.push(Token { text: raw.to_owned(), rank: Rank::Operator });
            continue;
        }
        let word = trim_word(raw);
        if word.is_empty() || !word.chars().any(char::is_alphanumeric) {
            continue;
        }
        let rank = if is_filler(word) {
            Rank::Filler
        } else if is_identifier(word, out.is_empty()) {
            Rank::Identifier
        } else {
            Rank::Word
        };
        out.push(Token { text: word.to_owned(), rank });
    }
}

fn joined(tokens: &[Token]) -> String {
    tokens.iter().map(|t| t.text.as_str()).collect::<Vec<_>>().join(" ")
}

fn fits(text: &str, limit: QueryLimit) -> bool {
    text.chars().count() <= limit.chars && text.split_whitespace().count() <= limit.words
}

/// `query` as an engine with this `limit` should get it: unchanged when it fits.
pub(super) fn fit(query: &str, limit: QueryLimit) -> String {
    if fits(query, limit) { query.to_owned() } else { reduce(query, limit) }
}

/// The most useful part of `query` that fits `limit`, in the query's own order.
pub(super) fn reduce(query: &str, limit: QueryLimit) -> String {
    let mut toks = tokens(query);
    let mut seen: Vec<String> = Vec::new();
    toks.retain(|t| {
        let key = t.text.to_lowercase();
        if seen.contains(&key) {
            false
        } else {
            seen.push(key);
            true
        }
    });
    // A phrase too long to keep whole gives way to its words.
    if toks.iter().any(|t| t.rank == Rank::Phrase && t.text.chars().count() > limit.chars / 2) {
        let long: Vec<Token> = toks
            .drain(..)
            .flat_map(|t| {
                if t.rank == Rank::Phrase && t.text.chars().count() > limit.chars / 2 {
                    let mut words = Vec::new();
                    words_into(&format!("x {}", t.text.trim_matches('"')), &mut words);
                    words.remove(0);
                    words
                } else {
                    vec![t]
                }
            })
            .collect();
        toks = long;
    }
    // Filler always goes (unless it is all there is). If that is not enough, words before
    // identifiers before phrases. Within words the shortest go first, since longer ones tend to be
    // the distinctive ones; otherwise the later ones, since people lead with what matters.
    if toks.iter().any(|t| t.rank != Rank::Filler) {
        toks.retain(|t| t.rank != Rank::Filler);
    }
    for rank in [Rank::Filler, Rank::Word, Rank::Identifier, Rank::Phrase] {
        // The last token stays: better a cut query than none.
        while toks.len() > 1 && !fits(&joined(&toks), limit) {
            let victim = toks
                .iter()
                .enumerate()
                .filter(|(_, t)| t.rank == rank)
                .min_by_key(|(i, t)| {
                    let len = if rank == Rank::Word { t.text.chars().count() } else { 0 };
                    (len, usize::MAX - i)
                })
                .map(|(i, _)| i);
            let Some(i) = victim else { break };
            toks.remove(i);
        }
    }
    let mut text = joined(&toks);
    if text.chars().count() > limit.chars {
        // One token longer than the limit: cut it, at a word boundary when there is one.
        let cut: String = text.chars().take(limit.chars).collect();
        text = match cut.rfind(' ') {
            Some(i) if i > limit.chars / 2 => cut[..i].to_owned(),
            _ => cut,
        };
    }
    text
}

/// The words a result should contain to be about `query`: operators and filler left out, lower case,
/// three characters or more. Empty when the query is in a script without spaces between words (a
/// word count means nothing there).
pub(super) fn significant_terms(query: &str) -> Vec<String> {
    if query.chars().any(is_cjk) {
        return Vec::new();
    }
    let mut out: Vec<String> = Vec::new();
    for word in query.split_whitespace().filter(|w| !is_operator(w)) {
        for piece in word.split(|c: char| !(c.is_alphanumeric() || c == '_')) {
            let piece = piece.to_lowercase();
            if piece.chars().count() >= 3 && !FILLER.contains(&piece.as_str()) && !out.contains(&piece) {
                out.push(piece);
            }
        }
    }
    out
}

/// Characters with no visible form, which can carry text nobody sees: format characters, zero-width
/// characters, Unicode tag characters and variation selectors (data can be encoded in runs of the
/// last two). A query is sent as the user was shown it, and result text reaches the model as it would
/// read on a screen. Dropping them costs a search nothing.
pub(super) fn is_hidden(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{034F}'
            | '\u{061C}'
            | '\u{115F}'
            | '\u{1160}'
            | '\u{17B4}'
            | '\u{17B5}'
            | '\u{180B}'..='\u{180F}'
            | '\u{200B}'..='\u{200F}'
            | '\u{2028}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{3164}'
            | '\u{FE00}'..='\u{FE0F}'
            | '\u{FEFF}'
            | '\u{FFA0}'
            | '\u{FFF0}'..='\u{FFFB}'
            | '\u{1BCA0}'..='\u{1BCA3}'
            | '\u{1D173}'..='\u{1D17A}'
            | '\u{E0000}'..='\u{E0FFF}'
    )
}

/// Chinese, Japanese or Korean script.
pub(super) fn is_cjk(c: char) -> bool {
    matches!(c, '\u{3040}'..='\u{30ff}' | '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}' | '\u{f900}'..='\u{faff}' | '\u{ac00}'..='\u{d7af}')
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEEPSEEK: QueryLimit = QueryLimit { chars: 128, words: usize::MAX };

    #[test]
    fn a_query_that_fits_is_left_alone() {
        let q = "\"future cannot be sent between threads safely\" tokio::spawn MutexGuard";
        assert_eq!(fit(q, DEEPSEEK), q);
    }

    #[test]
    fn a_pasted_panic_keeps_its_identifiers_and_phrase() {
        let q = "thread 'tokio-runtime-worker' panicked: called Result::unwrap() on an Err value: SqliteFailure(Error { code: DatabaseBusy, extended_code: 5 }, Some(\"database is locked\")) when several async tasks write to the same sqlite database in WAL mode through rusqlite with a connection pool, what is the correct way to serialize the writes without blocking the tokio runtime";
        let out = fit(q, DEEPSEEK);
        assert!(out.chars().count() <= 128, "{out}");
        for keep in ["\"database is locked\"", "DatabaseBusy", "SqliteFailure", "Result::unwrap", "tokio-runtime-worker"] {
            assert!(out.contains(keep), "`{keep}` missing from: {out}");
        }
        assert!(!out.contains(" the ") && !out.contains('{'), "{out}");
        assert!(!out.contains("Error") && !out.contains(" 5 "), "words every error has, and bare numbers, go first: {out}");
    }

    #[test]
    fn a_question_keeps_its_distinctive_words() {
        let q = "how do I assemble streaming tool call deltas that arrive in fragments across several server sent event chunks from an OpenAI compatible chat completions endpoint when writing the client in Rust with reqwest";
        let out = fit(q, DEEPSEEK);
        assert!(out.chars().count() <= 128, "{out}");
        for keep in ["streaming", "deltas", "OpenAI", "Rust", "reqwest"] {
            assert!(out.contains(keep), "`{keep}` missing from: {out}");
        }
        assert!(!out.starts_with("how"), "{out}");
    }

    #[test]
    fn operators_survive_and_the_word_limit_counts() {
        let q = "site:docs.rs how do I use the watch channel in tokio to notify several tasks about a changed configuration value -deprecated";
        let out = reduce(q, QueryLimit { chars: 400, words: 8 });
        assert!(out.contains("site:docs.rs") && out.contains("-deprecated"), "{out}");
        assert!(out.split_whitespace().count() <= 8, "{out}");
    }

    #[test]
    fn an_oversized_phrase_gives_way_and_one_huge_token_is_cut() {
        let long = format!("\"{}\"", "word ".repeat(100).trim());
        let out = reduce(&long, DEEPSEEK);
        assert!(out.chars().count() <= 128 && !out.contains('"'), "{out}");
        let huge = "x".repeat(500);
        assert_eq!(fit(&huge, DEEPSEEK).chars().count(), 128);
    }

    #[test]
    fn repeats_go_and_a_lone_quote_is_harmless() {
        assert_eq!(reduce("rust async runtime rust async runtime", QueryLimit { chars: 100, words: 3 }), "rust async runtime");
        assert_eq!(reduce("say \"hello world", QueryLimit { chars: 8, words: 1 }), "hello");
    }

    #[test]
    fn the_query_stays_in_its_own_order() {
        let out = reduce("alpha beta_one gamma delta_two", QueryLimit { chars: 100, words: 3 });
        assert_eq!(out, "alpha beta_one delta_two");
    }

    #[test]
    fn significant_terms_skip_operators_and_filler() {
        assert_eq!(significant_terms("site:docs.rs how to use tokio::sync::watch"), vec!["tokio", "sync", "watch"]);
        assert_eq!(significant_terms("\"database is locked\" busy_timeout -wal"), vec!["database", "locked", "busy_timeout"]);
        assert_eq!(significant_terms("como configurar proxy reverso"), vec!["como", "configurar", "proxy", "reverso"]);
        assert!(significant_terms("错误码 pnpm").is_empty());
    }
}
