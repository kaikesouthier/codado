//! Full-text search over session titles and Text/Reasoning parts (SQLite FTS5).
//!
//! # Tokens
//! Text is tokenized here, in Rust, for both the index and the query, and FTS5 gets the folded
//! tokens joined by spaces (its `ascii` tokenizer then splits on exactly those spaces). One
//! tokenizer on both sides means the highlights computed for a snippet always agree with what
//! FTS5 matched. A token is a run of letters and digits (`_` and punctuation separate tokens, so
//! `parse_args` is `parse` + `args`), folded to lower case with Latin diacritics removed
//! (`Função` → `funcao`) and fullwidth forms mapped to ASCII. Han, kana, Hangul and Bopomofo
//! characters are one token each (unigrams), so a CJK word is found as a phrase of its characters
//! anywhere in a sentence that has no spaces.
//!
//! # Tables (schema v2)
//! - `search_fts`: FTS5 table with the columns `title`, `body` (Text parts) and `thinking`
//!   (Reasoning parts), `secure-delete` on. Its content is the folded tokens, not the original
//!   text. Keeping them is what lets a delete remove every entry of the document from the index
//!   right away, terms included (data at rest, SEC-SECRETS-16): a contentless table
//!   (`content=''` with `contentless_delete=1`) only tombstones deleted rows and keeps their
//!   terms in the segments until a merge, which `tests/search.rs` caught on disk.
//! - `search_docs`: one row per indexed document, keyed by `(doc, idx)` where `doc` is the
//!   message id and `idx` the part index, or `doc` = session id and `idx = -1` for the title. Its
//!   integer primary key is the FTS rowid (stable across `VACUUM`), and `hash` is a digest of the
//!   indexed tokens, so re-indexing unchanged text is skipped.
//! - `search_pending`: documents whose index may be stale (a part written but not indexed yet,
//!   back-fill after the migration). Kept in the database so a crash loses nothing: what is left
//!   is indexed after the next open.
//!
//! # When documents are indexed (writer thread, see `writer.rs`)
//! - `insert_message`: its Text/Reasoning parts at once (they are complete), tokenized by the
//!   caller, off the writer thread.
//! - `upsert_part` / `upsert_part_nowait`: only marked pending. Streaming checkpoints are not
//!   re-tokenized; a part is indexed when its message's header is written (the message finished)
//!   or when nothing touched it for [`DEBOUNCE`]. Those background rounds are small, run when no
//!   write is waiting, and are separate transactions, so they never delay a caller's commit
//!   (unless settled parts waited [`STARVED`] past due under constant load). A mark left at
//!   shutdown or by a crash is indexed after the next open.
//! - `upsert_session`: the title, when its digest changed.
//! - `delete_session`: every document of the session is removed in the same transaction.

use codado_core::{MessageId, Part, SessionId};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::{Result, SqlCtx};

/// Longest prefix of a document (in chars) that is indexed; the rest of a huge part is not
/// searchable. Snippets are taken from the same prefix.
pub(crate) const MAX_INDEX_CHARS: usize = 200_000;
/// Longest token, in bytes of its folded form; longer runs (base64, minified code) are cut.
const MAX_TOKEN_BYTES: usize = 128;
/// Words of a query beyond this are ignored.
const MAX_QUERY_WORDS: usize = 16;
const MAX_QUERY_CHARS: usize = 512;
/// Most hits one search returns.
pub(crate) const MAX_LIMIT: usize = 200;
/// Length budget of a snippet, in chars (ellipses excluded).
const SNIPPET_CHARS: usize = 160;
/// Context kept before the first match of a snippet, in chars.
const SNIPPET_LEAD: usize = 40;
/// A part nobody wrote to for this long is indexed even without a header update.
pub(crate) const DEBOUNCE: Duration = Duration::from_secs(2);
/// Indexing yields to writes (a round runs when no write is waiting), unless settled parts have
/// waited this long past their due time; then a round joins the next batch.
const STARVED: Duration = Duration::from_secs(5);
/// Bounds of one indexing round (a few milliseconds of work), so a write that arrives while a
/// round runs, or a large back-fill, is never held up for long.
const ROUND_DOCS: usize = 32;
const ROUND_BYTES: usize = 48 << 10;
/// Upper estimate of what one round appends to the WAL (stored tokens, index pages, the
/// mapping rows), reported to the background checkpointer.
pub(crate) const ROUND_WAL_ESTIMATE: u64 = (3 * ROUND_BYTES + 16 * 4096) as u64;
/// After a failed round its parts wait this long before the next attempt (no retry storm when
/// the index is damaged or the disk is full).
const RETRY_AFTER_FAILURE: Duration = Duration::from_secs(30);
/// bm25 weights of the `title`, `body` and `thinking` columns.
const RANKING: &str = "bm25(search_fts, 4.0, 1.0, 0.5)";

/// One search result: the best-matching document of one session.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SearchHit {
    pub session_id: SessionId,
    /// The message whose part matched; `None` when the session title matched.
    #[serde(default)]
    pub message_id: Option<MessageId>,
    pub title: String,
    /// One line of plain text (never HTML; control, bidi and zero-width characters removed),
    /// with `…` where text was cut.
    pub snippet: String,
    /// Sorted, non-overlapping half-open `[start, end)` ranges into `snippet`, counted in chars
    /// (Unicode scalar values, not UTF-16 units).
    #[serde(default)]
    pub highlights: Vec<(usize, usize)>,
    /// The session's `updated_at`.
    pub updated_at: i64,
}

// ---- tokens ---------------------------------------------------------------------------------

/// A token of a text: its span in chars and its folded form.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Token {
    pub(crate) start: usize,
    pub(crate) end: usize,
    pub(crate) folded: String,
}

/// Characters of scripts written without spaces between words: each is a token of its own.
fn is_unigram(c: char) -> bool {
    matches!(
        c as u32,
        0x1100..=0x11FF       // Hangul Jamo
            | 0x3040..=0x30FF // Hiragana, Katakana
            | 0x3100..=0x312F // Bopomofo
            | 0x3130..=0x318F // Hangul compatibility Jamo
            | 0x31F0..=0x31FF // Katakana phonetic extensions
            | 0x3400..=0x4DBF // CJK extension A
            | 0x4E00..=0x9FFF // CJK unified ideographs
            | 0xAC00..=0xD7AF // Hangul syllables
            | 0xF900..=0xFAFF // CJK compatibility ideographs
            | 0xFF66..=0xFF9F // halfwidth Katakana
            | 0x20000..=0x323AF // CJK extensions B-H
    )
}

/// Combining marks: part of the token they follow, dropped from its folded form (diacritics).
fn is_combining(c: char) -> bool {
    matches!(
        c as u32,
        0x0300..=0x036F
            | 0x0483..=0x0489
            | 0x0591..=0x05BD
            | 0x05BF
            | 0x05C1..=0x05C2
            | 0x05C4..=0x05C5
            | 0x05C7
            | 0x0610..=0x061A
            | 0x064B..=0x065F
            | 0x0670
            | 0x06D6..=0x06DC
            | 0x06DF..=0x06E4
            | 0x06E7..=0x06E8
            | 0x06EA..=0x06ED
            | 0x1AB0..=0x1AFF
            | 0x1DC0..=0x1DFF
            | 0x20D0..=0x20FF
            | 0xFE20..=0xFE2F
    )
}

/// The base letters of a lower-case Latin letter with a diacritic (or a ligature's letters).
fn strip_diacritic(c: char) -> Option<&'static str> {
    Some(match c as u32 {
        0xE0..=0xE5 | 0x101 | 0x103 | 0x105 | 0x1CE | 0x1EA0..=0x1EB7 => "a",
        0xE6 => "ae",
        0xE7 | 0x107 | 0x109 | 0x10B | 0x10D => "c",
        0xF0 | 0x10F | 0x111 => "d",
        0xE8..=0xEB | 0x113 | 0x115 | 0x117 | 0x119 | 0x11B | 0x1EB8..=0x1EC7 => "e",
        0x11D | 0x11F | 0x121 | 0x123 => "g",
        0x125 | 0x127 => "h",
        0xEC..=0xEF | 0x129 | 0x12B | 0x12D | 0x12F | 0x131 | 0x1D0 | 0x1EC8..=0x1ECB => "i",
        0x133 => "ij",
        0x135 => "j",
        0x137 | 0x138 => "k",
        0x13A | 0x13C | 0x13E | 0x140 | 0x142 => "l",
        0xF1 | 0x144 | 0x146 | 0x148 | 0x149 | 0x14B => "n",
        0xF2..=0xF6 | 0xF8 | 0x14D | 0x14F | 0x151 | 0x1A1 | 0x1D2 | 0x1ECC..=0x1EE3 => "o",
        0x153 => "oe",
        0x155 | 0x157 | 0x159 => "r",
        0xDF => "ss",
        0x15B | 0x15D | 0x15F | 0x161 | 0x17F | 0x219 => "s",
        0x163 | 0x165 | 0x167 | 0x21B => "t",
        0xFE => "th",
        0xF9..=0xFC
        | 0x169
        | 0x16B
        | 0x16D
        | 0x16F
        | 0x171
        | 0x173
        | 0x1B0
        | 0x1D4
        | 0x1D6
        | 0x1D8
        | 0x1DA
        | 0x1DC
        | 0x1EE4..=0x1EF1 => "u",
        0x175 => "w",
        0xFD | 0xFF | 0x177 | 0x1EF2..=0x1EF9 => "y",
        0x17A | 0x17C | 0x17E => "z",
        _ => return None,
    })
}

/// Appends the folded form of `c`: lower case, diacritics removed, fullwidth forms as ASCII.
fn fold_into(c: char, out: &mut String) {
    if c.is_ascii() {
        out.push(c.to_ascii_lowercase());
        return;
    }
    if is_combining(c) {
        return;
    }
    let c = match c as u32 {
        0xFF01..=0xFF5E => char::from_u32(c as u32 - 0xFEE0).unwrap_or(c),
        _ => c,
    };
    for l in c.to_lowercase() {
        if is_combining(l) {
            continue;
        }
        match strip_diacritic(l) {
            Some(base) => out.push_str(base),
            None => out.push(l),
        }
    }
}

fn truncate_at_char_boundary(s: &mut String, max: usize) {
    if s.len() > max {
        let mut cut = max;
        while !s.is_char_boundary(cut) {
            cut -= 1;
        }
        s.truncate(cut);
    }
}

/// Walks the tokens of the first `max_chars` chars of `text`, calling `emit(start, end, folded)`
/// for each, with one reused buffer (indexing allocates nothing per token). Returns whether
/// `text` is longer than `max_chars`.
fn scan(text: &str, max_chars: usize, emit: &mut dyn FnMut(usize, usize, &str)) -> bool {
    fn finish(buf: &mut String, start: &mut Option<usize>, end: usize, emit: &mut dyn FnMut(usize, usize, &str)) {
        if let Some(s) = start.take() {
            truncate_at_char_boundary(buf, MAX_TOKEN_BYTES);
            if !buf.is_empty() {
                emit(s, end, buf);
            }
            buf.clear();
        }
    }
    let mut buf = String::new();
    let mut start: Option<usize> = None;
    let mut end = 0usize;
    let mut chars = text.chars();
    let mut i = 0usize;
    while i < max_chars {
        let Some(c) = chars.next() else {
            finish(&mut buf, &mut start, end, emit);
            return false;
        };
        let alnum = c.is_alphanumeric();
        if alnum && is_unigram(c) {
            finish(&mut buf, &mut start, end, emit);
            fold_into(c, &mut buf);
            start = Some(i);
            finish(&mut buf, &mut start, i + 1, emit);
        } else if alnum || (start.is_some() && is_combining(c)) {
            start.get_or_insert(i);
            end = i + 1;
            if buf.len() <= MAX_TOKEN_BYTES {
                fold_into(c, &mut buf);
            }
        } else {
            finish(&mut buf, &mut start, end, emit);
        }
        i += 1;
    }
    finish(&mut buf, &mut start, end, emit);
    chars.next().is_some()
}

/// The tokens of the first `max_chars` chars of `text`, and whether `text` is longer than that.
pub(crate) fn tokenize(text: &str, max_chars: usize) -> (Vec<Token>, bool) {
    let mut out = Vec::new();
    let longer = scan(text, max_chars, &mut |start, end, folded| {
        out.push(Token { start, end, folded: folded.to_owned() });
    });
    (out, longer)
}

// ---- documents ------------------------------------------------------------------------------

/// The FTS5 column a document is indexed in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Column {
    Title,
    Body,
    Thinking,
}

impl Column {
    fn tag(self) -> u8 {
        match self {
            Column::Title => b't',
            Column::Body => b'b',
            Column::Thinking => b'r',
        }
    }
}

/// A document ready for the index: its folded tokens joined by spaces.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct IndexDoc {
    pub(crate) column: Column,
    pub(crate) body: String,
    pub(crate) hash: i64,
}

impl IndexDoc {
    /// `None` when the text has no tokens (nothing to find).
    pub(crate) fn new(column: Column, text: &str) -> Option<IndexDoc> {
        let mut body = String::with_capacity(text.len().min(MAX_INDEX_CHARS * 4) + 1);
        scan(text, MAX_INDEX_CHARS, &mut |_, _, folded| {
            if !body.is_empty() {
                body.push(' ');
            }
            body.push_str(folded);
        });
        if body.is_empty() {
            return None;
        }
        body.shrink_to_fit();
        let hash = fnv1a(column.tag(), body.as_bytes());
        Some(IndexDoc { column, body, hash })
    }

    fn columns(&self) -> [&str; 3] {
        match self.column {
            Column::Title => [&self.body, "", ""],
            Column::Body => ["", &self.body, ""],
            Column::Thinking => ["", "", &self.body],
        }
    }
}

/// 64-bit FNV-1a: stable across builds (unlike `DefaultHasher`), which matters because the
/// digest is stored.
fn fnv1a(tag: u8, bytes: &[u8]) -> i64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in std::iter::once(&tag).chain(bytes) {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h as i64
}

/// Whether a part's text is searchable (Text and Reasoning parts are).
pub(crate) fn is_indexed(part: &Part) -> bool {
    matches!(part, Part::Text { .. } | Part::Reasoning { .. })
}

/// The index document of a part, when it is searchable and has any token.
pub(crate) fn part_doc(part: &Part) -> Option<IndexDoc> {
    match part {
        Part::Text { text } => IndexDoc::new(Column::Body, text),
        Part::Reasoning { text, .. } => IndexDoc::new(Column::Thinking, text),
        _ => None,
    }
}

fn column_of_type(kind: &str) -> Option<Column> {
    match kind {
        "text" => Some(Column::Body),
        "reasoning" => Some(Column::Thinking),
        _ => None,
    }
}

// ---- index maintenance (writer thread) ------------------------------------------------------

/// Writes the index entry of one document, replacing the previous one. Unchanged text (same
/// digest) costs one lookup.
pub(crate) fn put_doc(
    conn: &Connection,
    session_id: &str,
    doc: &str,
    idx: i64,
    d: &IndexDoc,
) -> rusqlite::Result<()> {
    let existing: Option<(i64, i64)> = conn
        .prepare_cached("SELECT id, hash FROM search_docs WHERE doc = ?1 AND idx = ?2")?
        .query_row(params![doc, idx], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    let id = match existing {
        Some((_, hash)) if hash == d.hash => return Ok(()),
        Some((id, _)) => {
            conn.prepare_cached("DELETE FROM search_fts WHERE rowid = ?1")?.execute([id])?;
            conn.prepare_cached("UPDATE search_docs SET session_id = ?2, hash = ?3 WHERE id = ?1")?
                .execute(params![id, session_id, d.hash])?;
            id
        }
        None => {
            conn.prepare_cached("INSERT INTO search_docs (session_id, doc, idx, hash) VALUES (?1, ?2, ?3, ?4)")?
                .execute(params![session_id, doc, idx, d.hash])?;
            conn.last_insert_rowid()
        }
    };
    let [title, body, thinking] = d.columns();
    conn.prepare_cached("INSERT INTO search_fts (rowid, title, body, thinking) VALUES (?1, ?2, ?3, ?4)")?
        .execute(params![id, title, body, thinking])?;
    Ok(())
}

/// Removes the index entry of one document, if it has one.
pub(crate) fn drop_doc(conn: &Connection, doc: &str, idx: i64) -> rusqlite::Result<()> {
    let id: Option<i64> = conn
        .prepare_cached("SELECT id FROM search_docs WHERE doc = ?1 AND idx = ?2")?
        .query_row(params![doc, idx], |r| r.get(0))
        .optional()?;
    if let Some(id) = id {
        conn.prepare_cached("DELETE FROM search_fts WHERE rowid = ?1")?.execute([id])?;
        conn.prepare_cached("DELETE FROM search_docs WHERE id = ?1")?.execute([id])?;
    }
    Ok(())
}

/// The title or part text a document currently has in the database, with the session it
/// belongs to. `None` when the row is gone, unreadable or not searchable.
fn current_text(conn: &Connection, doc: &str, idx: i64) -> rusqlite::Result<Option<(String, Column, String)>> {
    if idx < 0 {
        let mut stmt = conn.prepare_cached(
            "SELECT CASE WHEN json_valid(data) THEN json_extract(data, '$.title') END FROM sessions WHERE id = ?1",
        )?;
        let mut rows = stmt.query([doc])?;
        let Some(row) = rows.next()? else { return Ok(None) };
        let title = row.get_ref(0)?.as_str().ok().map(str::to_owned);
        return Ok(title.map(|t| (doc.to_owned(), Column::Title, t)));
    }
    let mut stmt = conn.prepare_cached(
        "SELECT m.session_id,
                CASE WHEN json_valid(p.data) THEN json_extract(p.data, '$.type') END,
                CASE WHEN json_valid(p.data) THEN json_extract(p.data, '$.text') END
         FROM parts p JOIN messages m ON m.id = p.message_id
         WHERE p.message_id = ?1 AND p.idx = ?2",
    )?;
    let mut rows = stmt.query(params![doc, idx])?;
    let Some(row) = rows.next()? else { return Ok(None) };
    let session_id: String = row.get(0)?;
    let column = row.get_ref(1)?.as_str().ok().and_then(column_of_type);
    let text = row.get_ref(2)?.as_str().ok().map(str::to_owned);
    Ok(match (column, text) {
        (Some(column), Some(text)) => Some((session_id, column, text)),
        _ => None,
    })
}

/// Brings one document's index entry up to date with the database and clears its pending
/// mark. Returns the length of the text it read, for the round budget.
pub(crate) fn reindex(conn: &Connection, doc: &str, idx: i64) -> rusqlite::Result<usize> {
    let current = current_text(conn, doc, idx)?;
    let read = current.as_ref().map_or(0, |(_, _, text)| text.len());
    match current.and_then(|(sid, column, text)| IndexDoc::new(column, &text).map(|d| (sid, d))) {
        Some((sid, d)) => put_doc(conn, &sid, doc, idx, &d)?,
        None => drop_doc(conn, doc, idx)?,
    }
    conn.prepare_cached("DELETE FROM search_pending WHERE doc = ?1 AND idx = ?2")?.execute(params![doc, idx])?;
    Ok(read)
}

/// Indexes the parts of a message that was just inserted (complete): `docs` are its searchable
/// parts, every other entry the message had is removed, and nothing of it stays pending.
pub(crate) fn index_message(
    conn: &Connection,
    session_id: &str,
    message_id: &str,
    docs: &[(u32, IndexDoc)],
) -> rusqlite::Result<()> {
    let stale: Vec<i64> = conn
        .prepare_cached("SELECT idx FROM search_docs WHERE doc = ?1 AND idx >= 0")?
        .query_map([message_id], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for idx in stale {
        if !docs.iter().any(|(i, _)| i64::from(*i) == idx) {
            drop_doc(conn, message_id, idx)?;
        }
    }
    for (idx, d) in docs {
        put_doc(conn, session_id, message_id, i64::from(*idx), d)?;
    }
    conn.prepare_cached("DELETE FROM search_pending WHERE doc = ?1 AND idx >= 0")?.execute([message_id])?;
    Ok(())
}

/// Indexes the pending parts of one message (its header was written: the message finished).
pub(crate) fn index_pending_of_message(conn: &Connection, message_id: &str) -> rusqlite::Result<()> {
    let pending: Vec<i64> = conn
        .prepare_cached("SELECT idx FROM search_pending WHERE doc = ?1 AND idx >= 0")?
        .query_map([message_id], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for idx in pending {
        reindex(conn, message_id, idx)?;
    }
    Ok(())
}

/// Marks a part pending. `searchable` is whether the new content is a Text/Reasoning part; a
/// part of another kind is marked only when an entry exists for its index (so that entry goes).
/// Returns whether a mark is now set.
pub(crate) fn mark_part(conn: &Connection, message_id: &str, idx: u32, searchable: bool) -> rusqlite::Result<bool> {
    if searchable {
        conn.prepare_cached("INSERT OR IGNORE INTO search_pending (doc, idx) VALUES (?1, ?2)")?
            .execute(params![message_id, i64::from(idx)])?;
        return Ok(true);
    }
    let marked = conn
        .prepare_cached(
            "INSERT OR IGNORE INTO search_pending (doc, idx)
             SELECT ?1, ?2 WHERE EXISTS (SELECT 1 FROM search_docs WHERE doc = ?1 AND idx = ?2)",
        )?
        .execute(params![message_id, i64::from(idx)])?;
    Ok(marked > 0)
}

/// Deletes every index entry and pending mark of one message's parts.
pub(crate) fn drop_message(conn: &Connection, message_id: &str) -> rusqlite::Result<()> {
    let indexed: Vec<i64> = conn
        .prepare_cached("SELECT idx FROM search_docs WHERE doc = ?1 AND idx >= 0")?
        .query_map([message_id], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for idx in indexed {
        drop_doc(conn, message_id, idx)?;
    }
    conn.prepare_cached("DELETE FROM search_pending WHERE doc = ?1 AND idx >= 0")?.execute([message_id])?;
    Ok(())
}

/// Deletes a session's title from the index, the one document a deleted session's row named.
/// Its messages' entries go a round at a time with the background purge (see `purge` and
/// [`delete_messages`]); until then search ignores them, as it only returns documents of sessions
/// that still have their row.
pub(crate) fn delete_title(conn: &Connection, session_id: &str) -> rusqlite::Result<usize> {
    let mut deleted = 0;
    for sql in [
        "DELETE FROM search_fts WHERE rowid IN (SELECT id FROM search_docs WHERE doc = ?1 AND idx = -1)",
        "DELETE FROM search_docs WHERE doc = ?1 AND idx = -1",
        "DELETE FROM search_pending WHERE doc = ?1 AND idx = -1",
    ] {
        deleted += conn.prepare_cached(sql)?.execute([session_id])?;
    }
    Ok(deleted)
}

/// Deletes the index entries and pending marks of the messages `chunk` selects: an SQL query
/// returning message ids, run with `params`. With `secure-delete` on the FTS table this is the
/// costly part of deleting a session, so the purge does it a round at a time.
pub(crate) fn delete_messages(conn: &Connection, chunk: &str, params: &[&dyn rusqlite::ToSql]) -> rusqlite::Result<usize> {
    let mut deleted = 0;
    for sql in [
        format!("DELETE FROM search_fts WHERE rowid IN (SELECT id FROM search_docs WHERE doc IN ({chunk}))"),
        format!("DELETE FROM search_docs WHERE doc IN ({chunk})"),
        format!("DELETE FROM search_pending WHERE doc IN ({chunk})"),
    ] {
        deleted += conn.prepare_cached(&sql)?.execute(params)?;
    }
    Ok(deleted)
}

/// Deletes every index entry and pending mark of a session that is left. Runs before its messages
/// are deleted (the pending marks are found through them); the purge's last round runs it to catch
/// anything its rounds did not see.
pub(crate) fn delete_session(conn: &Connection, session_id: &str) -> rusqlite::Result<usize> {
    let mut deleted = 0;
    for sql in [
        "DELETE FROM search_fts WHERE rowid IN (SELECT id FROM search_docs WHERE session_id = ?1)",
        "DELETE FROM search_docs WHERE session_id = ?1",
        "DELETE FROM search_pending WHERE (doc = ?1 AND idx = -1)
             OR doc IN (SELECT id FROM messages WHERE session_id = ?1)",
    ] {
        deleted += conn.prepare_cached(sql)?.execute([session_id])?;
    }
    Ok(deleted)
}

/// Whether anything is waiting to be indexed (a back-fill, or leftovers of a crash).
pub(crate) fn has_backlog(conn: &Connection) -> bool {
    conn.query_row("SELECT EXISTS (SELECT 1 FROM search_pending)", [], |r| r.get::<_, bool>(0))
        .unwrap_or(true)
}

/// The writer's view of parts written but not indexed yet: when each was last written. The
/// same documents are marked in `search_pending`, which outlives the process.
#[derive(Debug, Default)]
pub(crate) struct SearchQueue {
    touched: HashMap<String, HashMap<u32, Instant>>,
    /// `search_pending` may hold documents this map does not know (back-fill, crash).
    pub(crate) backlog: bool,
}

impl SearchQueue {
    pub(crate) fn new(backlog: bool) -> Self {
        Self { touched: HashMap::new(), backlog }
    }

    pub(crate) fn touch(&mut self, message_id: &str, idx: u32, now: Instant) {
        match self.touched.get_mut(message_id) {
            Some(parts) => {
                parts.insert(idx, now);
            }
            None => {
                self.touched.insert(message_id.to_owned(), HashMap::from([(idx, now)]));
            }
        }
    }

    pub(crate) fn forget_message(&mut self, message_id: &str) {
        self.touched.remove(message_id);
    }

    #[cfg(test)]
    fn has_touched(&self) -> bool {
        !self.touched.is_empty()
    }

    pub(crate) fn contains(&self, doc: &str, idx: i64) -> bool {
        u32::try_from(idx).is_ok_and(|idx| self.touched.get(doc).is_some_and(|p| p.contains_key(&idx)))
    }

    fn len(&self) -> usize {
        self.touched.values().map(HashMap::len).sum()
    }

    /// When the earliest written part settles.
    fn settles_at(&self) -> Option<Instant> {
        self.touched.values().flat_map(|p| p.values()).min().map(|&at| at + DEBOUNCE)
    }

    /// When the next indexing round is due, if any is.
    pub(crate) fn next_deadline(&self) -> Option<Instant> {
        if self.backlog {
            return Some(Instant::now());
        }
        self.settles_at()
    }

    pub(crate) fn due(&self, now: Instant) -> bool {
        self.backlog || self.settles_at().is_some_and(|at| at <= now)
    }

    /// Settled parts have waited [`STARVED`] for an idle moment: index them anyway.
    pub(crate) fn starved(&self, now: Instant) -> bool {
        self.settles_at().is_some_and(|at| at + STARVED <= now)
    }

    /// Removes and returns up to `max` documents untouched for [`DEBOUNCE`].
    fn take(&mut self, now: Instant, max: usize) -> Vec<(String, u32)> {
        let mut out = Vec::new();
        self.touched.retain(|message_id, parts| {
            parts.retain(|&idx, &mut at| {
                let take = out.len() < max && at + DEBOUNCE <= now;
                if take {
                    out.push((message_id.clone(), idx));
                }
                !take
            });
            !parts.is_empty()
        });
        out
    }

    /// Puts documents back as touched at `at` (a round failed, or ran out of budget).
    fn requeue(&mut self, docs: impl IntoIterator<Item = (String, u32)>, at: Instant) {
        for (message_id, idx) in docs {
            self.touch(&message_id, idx, at);
        }
    }
}

/// One indexing round, bounded by [`ROUND_DOCS`] and [`ROUND_BYTES`]: the parts untouched for
/// [`DEBOUNCE`], then, while a back-fill is pending, a chunk of `search_pending`. The caller runs
/// it inside a savepoint; on failure the taken parts are retried after [`RETRY_AFTER_FAILURE`]
/// and the back-fill stops until the next open (its marks are durable), and parts left over when
/// the budget ran out stay due.
pub(crate) fn index_round(conn: &Connection, queue: &mut SearchQueue) -> rusqlite::Result<()> {
    let now = Instant::now();
    let taken = queue.take(now, ROUND_DOCS);
    let mut done = 0usize;
    let mut budget = ROUND_BYTES;
    let result = (|| -> rusqlite::Result<()> {
        for (doc, idx) in &taken {
            if budget == 0 {
                break;
            }
            let read = reindex(conn, doc, i64::from(*idx))?;
            budget = budget.saturating_sub(read);
            done += 1;
        }
        if !queue.backlog || budget == 0 {
            return Ok(());
        }
        let limit = ROUND_DOCS + queue.len();
        let rows: Vec<(String, i64)> = conn
            .prepare_cached("SELECT doc, idx FROM search_pending LIMIT ?1")?
            .query_map([limit as i64], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let mut exhausted = rows.len() < limit;
        let mut backlog_done = 0usize;
        for (doc, idx) in &rows {
            // A part being written right now is indexed once it settles.
            if queue.contains(doc, *idx) {
                continue;
            }
            if backlog_done >= ROUND_DOCS || budget == 0 {
                exhausted = false;
                break;
            }
            let read = reindex(conn, doc, *idx)?;
            budget = budget.saturating_sub(read);
            backlog_done += 1;
        }
        if exhausted {
            queue.backlog = false;
        }
        Ok(())
    })();
    match &result {
        Err(_) => {
            queue.backlog = false;
            queue.requeue(taken, now + RETRY_AFTER_FAILURE - DEBOUNCE);
        }
        // Out of budget: the rest is still due, for the next round.
        Ok(()) => queue.requeue(taken.into_iter().skip(done), now.checked_sub(DEBOUNCE).unwrap_or(now)),
    }
    result
}

// ---- queries --------------------------------------------------------------------------------

/// One word of a query: a phrase of tokens (several when the word holds punctuation or CJK
/// characters). `prefix` makes the last token match any token it starts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Term {
    pub(crate) tokens: Vec<String>,
    pub(crate) prefix: bool,
}

/// A parsed query: the FTS5 expression and the terms it is made of.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Query {
    pub(crate) fts: String,
    pub(crate) terms: Vec<Term>,
}

/// Turns what a person typed into an FTS5 expression. Every word becomes a quoted phrase of its
/// tokens, so FTS5 operators (`AND`, `OR`, `NOT`, `NEAR`, `*`, `^`, `:`, `-`, parentheses,
/// quotes) are plain words or separators, never syntax. Words are ANDed. The last word matches
/// as a prefix while it is being typed (no trailing whitespace) and is at least two chars long;
/// a one-char last word is ignored unless it is the only word. `None` when nothing searchable
/// is left.
pub(crate) fn parse_query(input: &str) -> Option<Query> {
    let input: String = input.chars().take(MAX_QUERY_CHARS).collect();
    let typing = !input.ends_with(char::is_whitespace);
    let words: Vec<&str> = input.split_whitespace().collect();
    let mut terms: Vec<Term> = Vec::new();
    let mut last_word_is_last_term = false;
    for (i, word) in words.iter().enumerate() {
        let tokens: Vec<String> = tokenize(word, MAX_QUERY_CHARS).0.into_iter().map(|t| t.folded).collect();
        if tokens.is_empty() {
            continue;
        }
        if terms.len() == MAX_QUERY_WORDS {
            last_word_is_last_term = false;
            break;
        }
        let term = Term { tokens, prefix: false };
        // A repeated word adds nothing (and is not the term a prefix would apply to).
        last_word_is_last_term = i + 1 == words.len() && !terms.contains(&term);
        if !terms.contains(&term) {
            terms.push(term);
        }
    }
    if typing && last_word_is_last_term && let Some(last) = terms.last_mut() {
        let tail = last.tokens.last().map(String::as_str).unwrap_or_default();
        let mut chars = tail.chars();
        let first = chars.next();
        let single = chars.next().is_none();
        if !single {
            last.prefix = true;
        } else if last.tokens.len() == 1 && first.is_some_and(|c| !is_unigram(c)) && terms.len() > 1 {
            // A word that is one letter so far narrows nothing yet.
            terms.pop();
        }
    }
    if terms.is_empty() {
        return None;
    }
    let mut fts = String::new();
    for (i, term) in terms.iter().enumerate() {
        if i > 0 {
            fts.push(' ');
        }
        fts.push('"');
        for (j, token) in term.tokens.iter().enumerate() {
            if j > 0 {
                fts.push(' ');
            }
            // Tokens never hold quotes; doubling keeps the expression valid regardless.
            fts.push_str(&token.replace('"', "\"\""));
        }
        fts.push('"');
        if term.prefix {
            fts.push_str(" *");
        }
    }
    Some(Query { fts, terms })
}

/// Where a term matched in a text, as a char span.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Match {
    start: usize,
    end: usize,
    term: usize,
}

/// Every occurrence of every term, in text order. A phrase matches consecutive tokens, exactly
/// like FTS5 does on the same tokens.
fn find_matches(tokens: &[Token], terms: &[Term]) -> Vec<Match> {
    let mut out = Vec::new();
    for i in 0..tokens.len() {
        for (ti, term) in terms.iter().enumerate() {
            let k = term.tokens.len();
            if k == 0 || i + k > tokens.len() {
                continue;
            }
            let hit = term.tokens.iter().enumerate().all(|(j, want)| {
                let have = &tokens[i + j].folded;
                if term.prefix && j + 1 == k { have.starts_with(want.as_str()) } else { have == want }
            });
            if hit {
                out.push(Match { start: tokens[i].start, end: tokens[i + k - 1].end, term: ti });
            }
        }
    }
    out
}

/// The match to center the snippet on: the one followed (within the snippet) by the most
/// distinct terms; the earliest on ties.
fn best_anchor(matches: &[Match]) -> Option<usize> {
    let span = SNIPPET_CHARS - SNIPPET_LEAD;
    let mut best: Option<(u32, usize)> = None;
    for (i, m) in matches.iter().enumerate().take(256) {
        let mut seen = 0u64;
        for n in &matches[i..] {
            if n.start >= m.start + span {
                break;
            }
            seen |= 1u64 << (n.term % 64);
        }
        let distinct = seen.count_ones();
        if best.is_none_or(|(d, _)| distinct > d) {
            best = Some((distinct, i));
        }
    }
    best.map(|(_, i)| i)
}

/// Characters a snippet never shows: bidi controls and invisible format characters (they could
/// make it read differently than it is). Control characters and line breaks become spaces.
fn is_hidden(c: char) -> bool {
    matches!(
        c as u32,
        0x00AD | 0x061C | 0x180E | 0x200B..=0x200F | 0x202A..=0x202E | 0x2060..=0x206F | 0xFEFF | 0xFFF9..=0xFFFB
    )
}

/// A one-line plain-text excerpt of `text` around its best match, with the matches inside it.
pub(crate) fn snippet(text: &str, terms: &[Term]) -> (String, Vec<(usize, usize)>) {
    let (tokens, longer) = tokenize(text, MAX_INDEX_CHARS);
    let total = if longer { MAX_INDEX_CHARS } else { text.chars().count().min(MAX_INDEX_CHARS) };
    let matches = find_matches(&tokens, terms);
    let anchor = best_anchor(&matches).map(|i| matches[i]);
    let (mut lo, mut hi) = match anchor {
        Some(m) => {
            let lo = m.start.saturating_sub(SNIPPET_LEAD);
            (lo, (lo + SNIPPET_CHARS).max(m.end))
        }
        None => (0, SNIPPET_CHARS),
    };
    if hi > total {
        // Near the end: spend the budget on context before the match instead.
        lo = lo.saturating_sub(hi - total);
        hi = total;
    }
    // Never start or end in the middle of a word (unless it is the matched one).
    let straddling = |at: usize| tokens.iter().find(|t| t.start < at && at < t.end);
    if lo > 0
        && let Some(t) = straddling(lo)
    {
        lo = match anchor {
            Some(m) if t.end > m.start => t.start.min(m.start),
            _ => t.end,
        };
    }
    if hi < total
        && let Some(t) = straddling(hi)
        && t.start > lo
    {
        hi = match anchor {
            Some(m) if t.start < m.end => t.end.max(m.end),
            _ => t.start,
        };
    }

    let mut out = String::new();
    let mut len = 0usize;
    if lo > 0 {
        out.push('…');
        len += 1;
    }
    let base = len;
    // map[k]: index in `out` of the char at `lo + k` (or where it would be).
    let mut map = Vec::with_capacity(hi - lo + 1);
    let mut space = false;
    for c in text.chars().skip(lo).take(hi - lo) {
        if c.is_whitespace() || c.is_control() {
            map.push(len);
            space = len > base;
        } else if is_hidden(c) {
            map.push(len);
        } else {
            if space {
                out.push(' ');
                len += 1;
                space = false;
            }
            map.push(len);
            out.push(c);
            len += 1;
        }
    }
    map.push(len);
    if hi < total || longer {
        out.push('…');
    }
    let mut highlights: Vec<(usize, usize)> = Vec::new();
    for m in &matches {
        if m.start < lo || m.end > hi {
            continue;
        }
        let (s, e) = (map[m.start - lo], map[m.end - lo]);
        if s >= e {
            continue;
        }
        match highlights.last_mut() {
            Some(last) if s < last.1 => last.1 = last.1.max(e),
            _ => highlights.push((s, e)),
        }
    }
    (out, highlights)
}

pub(crate) fn search(conn: &Connection, input: &str, limit: usize) -> Result<Vec<SearchHit>> {
    let limit = limit.min(MAX_LIMIT);
    if limit == 0 {
        return Ok(Vec::new());
    }
    let Some(query) = parse_query(input) else { return Ok(Vec::new()) };
    let sql = format!(
        "WITH hits AS (
             SELECT rowid AS id, {RANKING} AS score FROM search_fts WHERE search_fts MATCH ?1
         ), best AS (
             SELECT d.session_id, d.doc, d.idx, h.score,
                    ROW_NUMBER() OVER (PARTITION BY d.session_id ORDER BY h.score, d.id DESC) AS rn
             FROM hits h JOIN search_docs d ON d.id = h.id
         )
         SELECT b.session_id, b.doc, b.idx, s.updated_at,
                CASE WHEN json_valid(s.data) THEN json_extract(s.data, '$.title') END,
                CASE WHEN b.idx >= 0 AND json_valid(p.data) THEN json_extract(p.data, '$.text') END
         FROM best b
         JOIN sessions s ON s.id = b.session_id
         LEFT JOIN parts p ON p.message_id = b.doc AND p.idx = b.idx
         WHERE b.rn = 1
         ORDER BY b.score, s.updated_at DESC, b.session_id
         LIMIT ?2"
    );
    let mut stmt = conn.prepare_cached(&sql).ctx("search sessions")?;
    let mut rows = stmt.query(params![query.fts, limit as i64]).ctx("search sessions")?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().ctx("search sessions")? {
        let session_id: String = row.get(0).ctx("search sessions")?;
        let doc: String = row.get(1).ctx("search sessions")?;
        let idx: i64 = row.get(2).ctx("search sessions")?;
        let updated_at: i64 = row.get(3).ctx("search sessions")?;
        let title = row.get_ref(4).ctx("search sessions")?.as_str().unwrap_or_default().to_owned();
        let text = row.get_ref(5).ctx("search sessions")?.as_str().ok().map(str::to_owned);
        let source = text.as_deref().unwrap_or(&title);
        let (snippet, highlights) = snippet(source, &query.terms);
        out.push(SearchHit {
            session_id: SessionId::from(session_id),
            message_id: (idx >= 0).then(|| MessageId::from(doc)),
            title,
            snippet,
            highlights,
            updated_at,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folded(text: &str) -> Vec<String> {
        tokenize(text, usize::MAX).0.into_iter().map(|t| t.folded).collect()
    }

    fn spans(text: &str) -> Vec<(usize, usize)> {
        tokenize(text, usize::MAX).0.into_iter().map(|t| (t.start, t.end)).collect()
    }

    /// The highlighted substrings of a snippet.
    fn marked(snippet: &str, highlights: &[(usize, usize)]) -> Vec<String> {
        let chars: Vec<char> = snippet.chars().collect();
        highlights.iter().map(|&(s, e)| chars[s..e].iter().collect()).collect()
    }

    fn terms(q: &str) -> Vec<Term> {
        parse_query(q).map(|q| q.terms).unwrap_or_default()
    }

    #[test]
    fn tokens_fold_case_diacritics_and_width() {
        assert_eq!(folded("Função AÇÃO naïve Straße"), ["funcao", "acao", "naive", "strasse"]);
        assert_eq!(folded("ＡＢＣ１２３"), ["abc123"]);
        // Decomposed accents stay inside the word.
        assert_eq!(folded("cafe\u{301} re\u{301}sume\u{301}"), ["cafe", "resume"]);
        assert_eq!(folded("İstanbul ĲSSEL Œuvre"), ["istanbul", "ijssel", "oeuvre"]);
        assert_eq!(folded("Tiếng Việt"), ["tieng", "viet"]);
    }

    #[test]
    fn tokens_split_on_punctuation_and_underscores() {
        assert_eq!(folded("parse_args(argv) -> Result<T>;"), ["parse", "args", "argv", "result", "t"]);
        assert_eq!(folded("v1.2.3 src/main.rs"), ["v1", "2", "3", "src", "main", "rs"]);
        assert!(folded("  --- ** \"\" ").is_empty());
    }

    #[test]
    fn cjk_characters_are_tokens_of_their_own() {
        assert_eq!(folded("解析器错误abc"), ["解", "析", "器", "错", "误", "abc"]);
        assert_eq!(folded("ファイル"), ["フ", "ァ", "イ", "ル"]);
        assert_eq!(folded("한국어 검색"), ["한", "국", "어", "검", "색"]);
        assert_eq!(spans("a解b"), [(0, 1), (1, 2), (2, 3)]);
    }

    #[test]
    fn token_spans_count_chars_not_bytes() {
        assert_eq!(spans("🎉 ünï x"), [(2, 5), (6, 7)]);
    }

    #[test]
    fn long_tokens_are_cut_and_text_is_capped() {
        let long = "x".repeat(1000);
        assert_eq!(folded(&long)[0].len(), MAX_TOKEN_BYTES);
        let (tokens, longer) = tokenize("aa bb cc", 4);
        assert_eq!(tokens.len(), 2);
        assert!(longer);
        assert!(!tokenize("aa bb", 5).1);
    }

    #[test]
    fn queries_quote_every_word_and_escape_operators() {
        let q = parse_query("parser AND bug").unwrap();
        assert_eq!(q.fts, r#""parser" "and" "bug" *"#);
        let q = parse_query("NOT x OR (y) NEAR(z, 3) title:foo ^bar \"baz\" -qux * ").unwrap();
        assert_eq!(q.fts, r#""not" "x" "or" "y" "near z" "3" "title foo" "bar" "baz" "qux""#);
        assert!(parse_query("").is_none());
        assert!(parse_query(" \" * ( ) ").is_none());
    }

    #[test]
    fn the_last_word_is_a_prefix_while_typing() {
        assert_eq!(parse_query("pars").unwrap().fts, r#""pars" *"#);
        assert_eq!(parse_query("pars ").unwrap().fts, r#""pars""#);
        // One letter narrows nothing yet: dropped, unless it is all there is.
        assert_eq!(parse_query("parser b").unwrap().fts, r#""parser""#);
        assert_eq!(parse_query("b").unwrap().fts, r#""b""#);
        // A CJK character is a whole token already.
        assert_eq!(parse_query("错误 解").unwrap().fts, r#""错 误" "解""#);
        // Punctuated words are phrases; the prefix applies to their last token.
        assert_eq!(parse_query("parse_ar").unwrap().fts, r#""parse ar" *"#);
    }

    #[test]
    fn queries_are_bounded() {
        let many: Vec<String> = (0..40).map(|i| format!("w{i}")).collect();
        let q = parse_query(&many.join(" ")).unwrap();
        assert_eq!(q.terms.len(), MAX_QUERY_WORDS);
        assert!(!q.terms.iter().any(|t| t.prefix), "the last word was cut, so it is not being typed");
        assert_eq!(parse_query("bug bug bug ").unwrap().terms.len(), 1);
    }

    #[test]
    fn snippet_highlights_match_the_terms() {
        let text = "We found the Parser bug yesterday; the parser now handles bugs.";
        let (s, h) = snippet(text, &terms("parser bug"));
        assert_eq!(s, text);
        assert_eq!(marked(&s, &h), ["Parser", "bug", "parser", "bugs"]);
    }

    #[test]
    fn snippet_is_one_line_of_plain_text() {
        let text = "line one\r\n\tline\u{1b}[31m two\u{202e}evil\u{200b} <b>bold</b>";
        let (s, h) = snippet(text, &terms("evil two"));
        assert_eq!(s, "line one line [31m twoevil <b>bold</b>");
        assert_eq!(marked(&s, &h), ["two", "evil"]);
    }

    #[test]
    fn snippet_windows_long_texts_around_the_best_match() {
        let filler = "lorem ipsum dolor sit amet ".repeat(40);
        let text = format!("{filler}the needle is here {filler}");
        let (s, h) = snippet(&text, &terms("needle"));
        assert!(s.starts_with('…') && s.ends_with('…'), "{s}");
        assert!(s.chars().count() <= SNIPPET_CHARS + 2, "{}", s.chars().count());
        assert_eq!(marked(&s, &h), ["needle"]);
        // Words are not cut at the edges.
        let inner = s.trim_matches('…');
        assert!(text.contains(inner), "{inner}");
        assert!(inner.starts_with(|c: char| c.is_alphanumeric()) && !inner.starts_with("orem"), "{inner}");
        // Prefers the place where most distinct terms are close together.
        let text = format!("alpha {filler} alpha beta gamma {filler} gamma");
        let (s, h) = snippet(&text, &terms("alpha beta gamma "));
        assert_eq!(marked(&s, &h), ["alpha", "beta", "gamma"], "{s}");
    }

    #[test]
    fn snippet_near_the_end_uses_context_before() {
        let text = format!("{} final word", "start ".repeat(100));
        let (s, h) = snippet(&text, &terms("word"));
        assert!(s.starts_with('…') && !s.ends_with('…'), "{s}");
        assert!(s.ends_with("final word"));
        assert!(s.chars().count() > 100, "the budget goes to the context before: {s}");
        assert_eq!(marked(&s, &h), ["word"]);
    }

    #[test]
    fn snippet_handles_cjk_prefixes_and_astral_chars() {
        let text = "日志：解析器错误 🎉 in the parsers module";
        let (s, h) = snippet(text, &terms("解析 pars"));
        assert_eq!(marked(&s, &h), ["解析", "parsers"]);
        // Offsets count chars: the emoji is one.
        let chars: Vec<char> = s.chars().collect();
        assert_eq!(chars[h[1].0..h[1].1].iter().collect::<String>(), "parsers");
        let (s, h) = snippet("no match at all", &terms("zzz"));
        assert_eq!((s.as_str(), h.len()), ("no match at all", 0));
    }

    #[test]
    fn index_docs_hash_their_column_and_tokens() {
        let a = IndexDoc::new(Column::Body, "Hello, World").unwrap();
        assert_eq!(a.body, "hello world");
        assert_eq!(a, IndexDoc::new(Column::Body, "hello world!").unwrap(), "same tokens, same doc");
        assert_ne!(a.hash, IndexDoc::new(Column::Thinking, "hello world").unwrap().hash);
        assert!(IndexDoc::new(Column::Title, " -- ").is_none());
    }

    #[test]
    fn a_failed_round_backs_off_instead_of_retrying_in_a_loop() {
        let mut conn = Connection::open_in_memory().unwrap();
        crate::schema::migrate(&mut conn).unwrap();
        conn.execute_batch(
            r#"INSERT INTO messages (id, session_id, seq, data) VALUES ('m1', 's1', 0, '{}');
               INSERT INTO parts (message_id, idx, data) VALUES ('m1', 0, '{"type":"text","text":"hello"}');
               INSERT INTO search_pending (doc, idx) VALUES ('m1', 0);
               DROP TABLE search_fts;"#,
        )
        .unwrap();
        let now = Instant::now();
        let mut q = SearchQueue::new(true);
        q.touch("m1", 0, now.checked_sub(DEBOUNCE).unwrap_or(now));
        assert!(index_round(&conn, &mut q).is_err());
        assert!(!q.backlog, "the back-fill waits for the next open");
        assert!(q.contains("m1", 0), "the part is kept");
        assert!(!q.due(Instant::now()), "and retried later, not at once");
        assert!(q.due(Instant::now() + RETRY_AFTER_FAILURE));
    }

    #[test]
    fn rounds_index_pending_documents_and_end_the_backlog() {
        let mut conn = Connection::open_in_memory().unwrap();
        crate::schema::migrate(&mut conn).unwrap();
        conn.execute_batch(
            r#"INSERT INTO sessions (id, updated_at, data) VALUES ('s1', 1, '{"title":"Some Title"}');
               INSERT INTO messages (id, session_id, seq, data) VALUES ('m1', 's1', 0, '{}');
               INSERT INTO parts (message_id, idx, data) VALUES ('m1', 0, '{"type":"text","text":"hello world"}');
               INSERT INTO parts (message_id, idx, data) VALUES ('m1', 1, '{"type":"tool_call"}');
               INSERT INTO search_pending (doc, idx) VALUES ('m1', 0), ('m1', 1), ('s1', -1), ('gone', 3);"#,
        )
        .unwrap();
        let mut q = SearchQueue::new(true);
        index_round(&conn, &mut q).unwrap();
        assert!(!q.backlog);
        let count = |sql: &str| conn.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap();
        assert_eq!(count("SELECT COUNT(*) FROM search_pending"), 0);
        assert_eq!(count("SELECT COUNT(*) FROM search_docs"), 2, "the text part and the title");
        assert_eq!(count("SELECT COUNT(*) FROM search_fts WHERE search_fts MATCH 'hello'"), 1);
        assert_eq!(count("SELECT COUNT(*) FROM search_fts WHERE search_fts MATCH 'title'"), 1);
    }

    #[test]
    fn the_queue_debounces_and_bounds_rounds() {
        let t0 = Instant::now();
        let mut q = SearchQueue::new(false);
        assert_eq!(q.next_deadline(), None);
        q.touch("m1", 0, t0);
        q.touch("m1", 1, t0 + Duration::from_secs(1));
        q.touch("m2", 0, t0);
        assert_eq!(q.next_deadline(), Some(t0 + DEBOUNCE));
        assert!(!q.due(t0 + Duration::from_millis(1999)));
        assert!(q.due(t0 + DEBOUNCE));
        let mut first = q.take(t0 + DEBOUNCE, 10);
        first.sort();
        assert_eq!(first, [("m1".to_owned(), 0), ("m2".to_owned(), 0)]);
        assert_eq!(q.len(), 1);
        assert!(q.take(t0 + DEBOUNCE, 10).is_empty(), "m1/1 has not settled yet");
        assert!(!q.starved(t0 + Duration::from_secs(7)));
        assert!(q.starved(t0 + Duration::from_secs(8)));
        assert_eq!(q.take(t0 + Duration::from_secs(3), 10), [("m1".to_owned(), 1)]);
        assert!(!q.has_touched());
        q.touch("m3", 0, t0);
        q.touch("m3", 1, t0);
        assert_eq!(q.take(t0 + DEBOUNCE, 1).len(), 1, "rounds are bounded");
        q.requeue([("m4".to_owned(), 0)], t0);
        assert!(q.contains("m4", 0) && !q.contains("m4", 1) && !q.contains("m4", -1));
        q.forget_message("m3");
        q.forget_message("m4");
        assert!(!q.has_touched());
        q.backlog = true;
        assert!(q.due(Instant::now()));
        assert!(!q.starved(Instant::now()), "a back-fill never forces itself into a batch");
    }
}
