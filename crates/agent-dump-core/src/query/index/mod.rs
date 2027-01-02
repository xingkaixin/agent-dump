use crate::output::i18n::t;
use crate::providers::contract::{Provider, ProviderInfo};
use crate::query::Query;
use crate::query::text::{Mode, TextQuery};
use crate::query::transcript::SessionFacets;
use crate::session::Session;
use crate::session::cache::SessionSignal;
use crate::session::usage::SessionUsage;
use crate::session::usage_cache::{
    UsageCache, UsageCacheEntry, fingerprint_from_signal,
};
use crate::storage::sqlite_cache::{self, OpenError};
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};
use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::io::Write;
use std::path::Path;

pub struct SearchIndex {
    connection: Connection,
}

pub struct IndexGroup<'a> {
    pub info: &'a ProviderInfo,
    pub provider: &'a dyn Provider,
    pub sessions: &'a [Session],
}

struct IndexedRow {
    signature: String,
    rowid: i64,
    observed: f64,
    content_hash: Vec<u8>,
    last_seen_at: f64,
}

struct PendingFtsRow {
    rowid: i64,
    agent: &'static str,
    session_id: String,
    cjk_title: String,
    cjk_content: String,
    trigram_title: String,
    trigram_content: String,
}

struct PendingSession<'a> {
    group: usize,
    session: &'a Session,
    signature: String,
    usage_fp: String,
    size: u64,
    known_content_hash: Option<[u8; 32]>,
}

struct PreparedText {
    raw: String,
    hash: [u8; 32],
    content_bytes: i64,
    encoded: bool,
    cjk_title: String,
    cjk_content: String,
    trigram_title: String,
    trigram_content: String,
    facets: SessionFacets,
    usage: Option<SessionUsage>,
}

struct CandidateRow {
    provider: String,
    id: String,
    rowid: i64,
    content_bytes: i64,
    updated_at: f64,
    created_at: f64,
}

enum SearchPlan {
    Fallback,
    Cjk(String),
    Trigram(String),
    Both { cjk: String, trigram: String },
}

pub type ExactTimes<'a> = HashMap<(&'a str, &'a str), (i64, i64)>;

pub struct SearchResult {
    pub provider: String,
    pub id: String,
    pub snippet: String,
    pub rank: f64,
}

fn parser_signature_version(provider: &str) -> Option<&'static str> {
    match provider {
        "antigravity-cli" | "opencode" | "grok" | "pi" | "codex" | "droid" => {
            Some("|v3")
        }
        "minimax" => None,
        _ => Some("|v2"),
    }
}

fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64()
}

// Derived text a batch holds until its write transaction commits. Past this,
// saving commits is not worth keeping more large transcripts alive.
const BATCH_BYTES: usize = 64 << 20;
const REBUILD_BATCH_BYTES: usize = 8 << 20;
const UNKNOWN_EXPANDED_CAP: usize = BATCH_BYTES / 4;
const BULK_DELETE_THRESHOLD: usize = 32;
const SCHEMA_VERSION: i64 = 7;
const DAY_SECONDS: f64 = 86_400.0;
const EXPIRY_SECONDS: f64 = 30.0 * DAY_SECONDS;
const BASE36: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
const ASCII_TRIGRAM_SPACE: u64 = 1 << 21;
const ASCII_TRIGRAM_WORDS: usize = (1 << 21) / 64;
const LARGE_TEXT_THRESHOLD: usize = 16 * 1024;
const CJK_BASE: u32 = 0x4E00;
const CJK_BIGRAM_TAG: u32 = 1 << 30;

const fn cjk(c: char) -> bool {
    matches!(c, '\u{4e00}'..='\u{9fff}')
}

fn first_cjk_byte(text: &str) -> Option<usize> {
    if text.is_ascii() {
        return None;
    }
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if (0xE4..=0xE9).contains(&bytes[i])
            && let Some(c) = text[i..].chars().next()
        {
            if cjk(c) {
                return Some(i);
            }
            i += c.len_utf8();
            continue;
        }
        i += 1;
    }
    None
}

// Collapses every Unicode simple-case-folding class (plus [iIİı]) and ASCII
// case so Rust-side trigram tokens match TextQuery regexes identically.
#[inline]
fn fold_trigram_char(c: char) -> char {
    if c.is_ascii() {
        return c.to_ascii_lowercase();
    }
    if cjk(c) {
        return c;
    }
    match c {
        'İ' | 'ı' => 'i',
        '\u{00b5}' => '\u{03bc}',
        '\u{017f}' => 's',
        '\u{0345}' | '\u{1fbe}' => '\u{03b9}',
        '\u{03c2}' => '\u{03c3}',
        '\u{03d0}' => '\u{03b2}',
        '\u{03d1}' => '\u{03b8}',
        '\u{03d5}' => '\u{03c6}',
        '\u{03d6}' => '\u{03c0}',
        '\u{03f0}' => '\u{03ba}',
        '\u{03f1}' => '\u{03c1}',
        '\u{03f5}' => '\u{03b5}',
        '\u{1c80}' => '\u{0432}',
        '\u{1c81}' => '\u{0434}',
        '\u{1c82}' => '\u{043e}',
        '\u{1c83}' => '\u{0441}',
        '\u{1c84}' | '\u{1c85}' => '\u{0442}',
        '\u{1c86}' => '\u{044a}',
        '\u{1c87}' => '\u{0463}',
        '\u{1c88}' => '\u{a64b}',
        '\u{1e9b}' => '\u{1e61}',
        '\u{1fd3}' => '\u{0390}',
        '\u{1fe3}' => '\u{03b0}',
        '\u{fb06}' => '\u{fb05}',
        _ => {
            let mut lower = c.to_lowercase();
            match (lower.next(), lower.next()) {
                (Some(folded), None) => folded.to_ascii_lowercase(),
                _ => c,
            }
        }
    }
}

#[inline]
const fn pack_trigram(c0: u32, c1: u32, c2: u32) -> u64 {
    if (c0 | c1 | c2) < 128 {
        ((c0 as u64) << 14) | ((c1 as u64) << 7) | (c2 as u64)
    } else {
        ASCII_TRIGRAM_SPACE
            + (((c0 as u64) << 42) | ((c1 as u64) << 21) | (c2 as u64))
    }
}

#[inline]
fn push_base36_u32(out: &mut String, mut value: u32) {
    let mut buf = [0u8; 7];
    let mut pos = buf.len();
    loop {
        pos -= 1;
        buf[pos] = BASE36[(value % 36) as usize];
        value /= 36;
        if value == 0 {
            break;
        }
    }
    for &b in &buf[pos..] {
        out.push(b as char);
    }
}

#[inline]
fn push_base36_u64(out: &mut String, mut value: u64) {
    if let Ok(small) = u32::try_from(value) {
        push_base36_u32(out, small);
        return;
    }
    let mut buf = [0u8; 13];
    let mut pos = buf.len();
    loop {
        pos -= 1;
        let digit = usize::try_from(value % 36).unwrap_or(0);
        buf[pos] = BASE36[digit];
        value /= 36;
        if value == 0 {
            break;
        }
    }
    for &b in &buf[pos..] {
        out.push(b as char);
    }
}

#[inline]
fn next_folded_char(text: &str, index: &mut usize) -> Option<u32> {
    let bytes = text.as_bytes();
    if *index >= bytes.len() {
        return None;
    }
    let b = bytes[*index];
    if b < 0x80 {
        *index += 1;
        Some(u32::from(b.to_ascii_lowercase()))
    } else {
        let ch = text[*index..].chars().next()?;
        *index += ch.len_utf8();
        Some(u32::from(fold_trigram_char(ch)))
    }
}

#[inline]
fn for_each_folded_trigram(text: &str, mut visit: impl FnMut(u32, u32, u32)) {
    let mut i = 0;
    let Some(mut c0) = next_folded_char(text, &mut i) else {
        return;
    };
    let Some(mut c1) = next_folded_char(text, &mut i) else {
        return;
    };
    let bytes = text.as_bytes();
    while i < bytes.len() {
        let b = bytes[i];
        let c2 = if b < 0x80 {
            i += 1;
            u32::from(b.to_ascii_lowercase())
        } else {
            let ch = text[i..].chars().next().unwrap();
            i += ch.len_utf8();
            u32::from(fold_trigram_char(ch))
        };
        visit(c0, c1, c2);
        c0 = c1;
        c1 = c2;
    }
}

#[derive(Default)]
struct TrigramScratch {
    ascii_bits: Vec<u64>,
    dirty_words: Vec<u16>,
    non_ascii: HashSet<u64>,
    small_buf: Vec<u64>,
}

impl TrigramScratch {
    fn encode(&mut self, text: &str) -> String {
        if text.len() < 3 {
            return String::new();
        }
        if text.len() < LARGE_TEXT_THRESHOLD {
            self.encode_small(text)
        } else {
            self.encode_large(text)
        }
    }

    fn encode_small(&mut self, text: &str) -> String {
        self.small_buf.clear();
        for_each_folded_trigram(text, |c0, c1, c2| {
            self.small_buf.push(pack_trigram(c0, c1, c2));
        });
        if self.small_buf.is_empty() {
            return String::new();
        }
        self.small_buf.sort_unstable();
        self.small_buf.dedup();
        let mut out = String::with_capacity(self.small_buf.len() * 6);
        for &packed in &self.small_buf {
            if !out.is_empty() {
                out.push(' ');
            }
            push_base36_u64(&mut out, packed);
        }
        out
    }

    fn encode_large(&mut self, text: &str) -> String {
        if self.ascii_bits.is_empty() {
            self.ascii_bits.resize(ASCII_TRIGRAM_WORDS, 0);
        }
        let ascii_bits = &mut self.ascii_bits[..ASCII_TRIGRAM_WORDS];
        let dirty_words = &mut self.dirty_words;
        let non_ascii = &mut self.non_ascii;
        let mut unique_ascii = 0usize;
        for_each_folded_trigram(text, |c0, c1, c2| {
            if (c0 | c1 | c2) < 128 {
                let idx = ((c0 << 14) | (c1 << 7) | c2) as usize;
                let word = idx >> 6;
                let bit = 1u64 << (idx & 63);
                let slot = &mut ascii_bits[word];
                let prev = *slot;
                if prev & bit == 0 {
                    if prev == 0 {
                        dirty_words.push(u16::try_from(word).unwrap());
                    }
                    *slot = prev | bit;
                    unique_ascii += 1;
                }
            } else {
                non_ascii.insert(pack_trigram(c0, c1, c2));
            }
        });
        if unique_ascii == 0 && non_ascii.is_empty() {
            return String::new();
        }
        let mut out =
            String::with_capacity(unique_ascii * 6 + non_ascii.len() * 12);
        for &w in dirty_words.iter() {
            let mut bits = ascii_bits[usize::from(w)];
            ascii_bits[usize::from(w)] = 0;
            let base = u32::from(w) << 6;
            while bits != 0 {
                let tz = bits.trailing_zeros();
                bits &= bits - 1;
                if !out.is_empty() {
                    out.push(' ');
                }
                push_base36_u32(&mut out, base | tz);
            }
        }
        dirty_words.clear();
        if !non_ascii.is_empty() {
            for packed in non_ascii.drain() {
                if !out.is_empty() {
                    out.push(' ');
                }
                push_base36_u64(&mut out, packed);
            }
            if non_ascii.capacity() > 4096 {
                non_ascii.shrink_to(1024);
            }
        }
        out
    }
}

#[inline]
const fn pack_cjk_unigram(c: char) -> u32 {
    (c as u32) - CJK_BASE
}

#[inline]
const fn pack_cjk_bigram(c0: char, c1: char) -> u32 {
    CJK_BIGRAM_TAG | (((c0 as u32) - CJK_BASE) << 15) | ((c1 as u32) - CJK_BASE)
}

#[inline]
fn push_cjk_token(out: &mut String, packed: u32) {
    if packed & CJK_BIGRAM_TAG != 0 {
        out.push('b');
        push_base36_u32(out, packed & !CJK_BIGRAM_TAG);
    } else {
        out.push('u');
        push_base36_u32(out, packed);
    }
}

#[inline]
fn for_each_cjk_token(text: &str, mut visit: impl FnMut(u32)) {
    let bytes = text.as_bytes();
    let mut i = 0;
    let mut prev_cjk: Option<char> = None;
    while i < bytes.len() {
        if bytes[i] < 0x80 {
            prev_cjk = None;
            i += 1;
            while i < bytes.len() && bytes[i] < 0x80 {
                i += 1;
            }
            continue;
        }
        let ch = text[i..].chars().next().unwrap();
        i += ch.len_utf8();
        if cjk(ch) {
            visit(pack_cjk_unigram(ch));
            if let Some(prev) = prev_cjk {
                visit(pack_cjk_bigram(prev, ch));
            }
            prev_cjk = Some(ch);
        } else {
            prev_cjk = None;
        }
    }
}

#[derive(Default)]
struct CjkScratch {
    small_buf: Vec<u32>,
    large_set: HashSet<u32>,
}

impl CjkScratch {
    fn encode(&mut self, text: &str) -> String {
        let Some(first) = first_cjk_byte(text) else {
            return String::new();
        };
        let tail = &text[first..];
        if tail.len() < LARGE_TEXT_THRESHOLD {
            self.encode_small(tail)
        } else {
            self.encode_large(tail)
        }
    }

    fn encode_small(&mut self, tail: &str) -> String {
        self.small_buf.clear();
        for_each_cjk_token(tail, |packed| self.small_buf.push(packed));
        if self.small_buf.is_empty() {
            return String::new();
        }
        self.small_buf.sort_unstable();
        self.small_buf.dedup();
        let mut out = String::with_capacity(self.small_buf.len() * 7);
        for &packed in &self.small_buf {
            if !out.is_empty() {
                out.push(' ');
            }
            push_cjk_token(&mut out, packed);
        }
        out
    }

    fn encode_large(&mut self, tail: &str) -> String {
        self.large_set.clear();
        for_each_cjk_token(tail, |packed| {
            self.large_set.insert(packed);
        });
        if self.large_set.is_empty() {
            return String::new();
        }
        let mut out = String::with_capacity(self.large_set.len() * 7);
        for packed in self.large_set.drain() {
            if !out.is_empty() {
                out.push(' ');
            }
            push_cjk_token(&mut out, packed);
        }
        if self.large_set.capacity() > 4096 {
            self.large_set.shrink_to(1024);
        }
        out
    }
}

fn content_hash(title: &str, content: &str) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update((title.len() as u64).to_le_bytes());
    hasher.update(title.as_bytes());
    hasher.update(content.as_bytes());
    hasher.finalize().into()
}

fn push_unique(terms: &mut Vec<String>, token: String) {
    if !terms.contains(&token) {
        terms.push(token);
    }
}

fn push_trigram_query_tokens(literal: &str, terms: &mut Vec<String>) {
    for_each_folded_trigram(literal, |c0, c1, c2| {
        let mut token = String::with_capacity(12);
        push_base36_u64(&mut token, pack_trigram(c0, c1, c2));
        push_unique(terms, token);
    });
}

fn push_cjk_query_tokens(run: &str, terms: &mut Vec<String>) {
    let mut chars = run.chars();
    let Some(first) = chars.next() else {
        return;
    };
    let Some(second) = chars.next() else {
        let mut token = String::with_capacity(5);
        push_cjk_token(&mut token, pack_cjk_unigram(first));
        push_unique(terms, token);
        return;
    };
    let mut prev = first;
    for cur in std::iter::once(second).chain(chars) {
        let mut token = String::with_capacity(8);
        push_cjk_token(&mut token, pack_cjk_bigram(prev, cur));
        push_unique(terms, token);
        prev = cur;
    }
}

fn cjk_runs(text: &str) -> Vec<&str> {
    let mut runs = Vec::new();
    let mut start = None;
    for (idx, c) in text.char_indices() {
        if cjk(c) {
            start.get_or_insert(idx);
        } else if let Some(begin) = start.take() {
            runs.push(&text[begin..idx]);
        }
    }
    if let Some(begin) = start {
        runs.push(&text[begin..]);
    }
    runs
}

fn search_plan(query: &TextQuery) -> SearchPlan {
    if query.literals.is_empty()
        || (query.mode == Mode::Phrase && query.literals[0].contains(' '))
    {
        return SearchPlan::Fallback;
    }
    let mut cjk_terms = Vec::new();
    let mut trigram_terms = Vec::new();
    for literal in &query.literals {
        if literal.contains('\0') {
            continue;
        }
        if literal.chars().all(cjk) {
            push_cjk_query_tokens(literal, &mut cjk_terms);
        } else if literal.chars().count() >= 3 {
            push_trigram_query_tokens(literal, &mut trigram_terms);
        } else {
            for run in cjk_runs(literal) {
                push_cjk_query_tokens(run, &mut cjk_terms);
            }
        }
    }
    match (cjk_terms.is_empty(), trigram_terms.is_empty()) {
        (true, true) => SearchPlan::Fallback,
        (false, true) => SearchPlan::Cjk(cjk_terms.join(" ")),
        (true, false) => SearchPlan::Trigram(trigram_terms.join(" ")),
        (false, false) => SearchPlan::Both {
            cjk: cjk_terms.join(" "),
            trigram: trigram_terms.join(" "),
        },
    }
}

// SQLite FTS5 bm25() returns 0.0 when content='' is combined with
// detail=column, so compute a scope-invariant BM25-style score from global
// document counts, title hits, and content byte length.
#[allow(
    clippy::cast_precision_loss,
    reason = "Document counts and byte lengths only scale ranking scores"
)]
fn candidate_score(
    total_docs: usize,
    matched_docs: usize,
    content_bytes: i64,
    title_matches: bool,
) -> f64 {
    let n = total_docs.max(matched_docs) as f64;
    let df = matched_docs as f64;
    let idf = ((n - df + 0.5) / (df + 0.5)).ln_1p();
    let tf_weight = if title_matches { 2.0 } else { 1.0 };
    let bytes = content_bytes.max(0) as f64;
    -(idf * tf_weight / 0.1f64.mul_add(bytes.ln_1p(), 1.0))
}

fn table_columns(
    connection: &Connection,
    table: &str,
) -> rusqlite::Result<Vec<(String, i64)>> {
    connection
        .prepare(&format!("PRAGMA table_info({table})"))?
        .query_map([], |r| Ok((r.get(1)?, r.get(5)?)))?
        .collect()
}

fn schema_valid(connection: &Connection) -> rusqlite::Result<bool> {
    let state = table_columns(connection, "index_state")?;
    let state_ok = [
        "updated_signature",
        "content_hash",
        "content_bytes",
        "last_seen_at",
        "session_updated_at",
    ]
    .iter()
    .all(|name| state.iter().any(|(n, _)| n == name))
        && state
            .iter()
            .filter(|(_, pk)| *pk != 0)
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>()
            == ["fts_rowid"];
    if !state_ok {
        return Ok(false);
    }
    let content = table_columns(connection, "session_content")?;
    let content_ok = ["fts_rowid", "title", "content"]
        .iter()
        .all(|name| content.iter().any(|(n, _)| n == name));
    if !content_ok {
        return Ok(false);
    }
    let facets = table_columns(connection, "session_facets")?;
    let facets_ok = [
        "fts_rowid",
        "has_error",
        "has_subagent",
        "files_json",
        "models_json",
    ]
    .iter()
    .all(|name| facets.iter().any(|(n, _)| n == name));
    if !facets_ok {
        return Ok(false);
    }
    let meta = table_columns(connection, "index_meta")?;
    let meta_ok = ["key", "value"]
        .iter()
        .all(|name| meta.iter().any(|(n, _)| n == name));
    if !meta_ok {
        return Ok(false);
    }
    let fts_count: i64 = connection.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name IN \
         ('sessions_fts', 'sessions_fts_trigram')",
        [],
        |row| row.get(0),
    )?;
    Ok(fts_count == 2)
}

fn last_cleanup_at(connection: &Connection) -> crate::Result<Option<f64>> {
    Ok(connection
        .query_row(
            "SELECT value FROM index_meta WHERE key = 'last_cleanup_at'",
            [],
            |row| row.get(0),
        )
        .optional()?)
}

// Rebuild FTS5 only when deleting >= 40% of indexed rows above the small-batch
// threshold, eliminating the 128-row full-rebuild cliff on large corpora.
const fn should_bulk_rebuild(to_delete: usize, remaining: usize) -> bool {
    remaining == 0
        || (to_delete > BULK_DELETE_THRESHOLD
            && to_delete.saturating_mul(3) >= remaining.saturating_mul(2))
}

fn estimate_session_bytes(
    source_path: &Path,
    size: u64,
    shared: usize,
) -> usize {
    if size == 0 {
        return UNKNOWN_EXPANDED_CAP;
    }
    let compressed = crate::storage::zstd::compressed(source_path)
        || source_path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("gz"));
    let shared = shared.max(1) as u64;
    let per_session = (size / shared).max(1);
    if compressed {
        usize::try_from(per_session)
            .unwrap_or(UNKNOWN_EXPANDED_CAP)
            .saturating_mul(5)
            .clamp(4096, UNKNOWN_EXPANDED_CAP)
    } else {
        usize::try_from(per_session)
            .unwrap_or(BATCH_BYTES)
            .saturating_mul(2)
            .max(4096)
    }
}

fn clear_all_tables(connection: &Connection) -> crate::Result<()> {
    connection.execute_batch(
        "DELETE FROM index_state; \
         DELETE FROM session_facets; \
         DELETE FROM session_content; \
         INSERT INTO sessions_fts(sessions_fts) VALUES('delete-all'); \
         INSERT INTO sessions_fts_trigram(sessions_fts_trigram) \
         VALUES('delete-all');",
    )?;
    Ok(())
}

fn rebuild_fts_from_content(connection: &Connection) -> crate::Result<()> {
    connection.execute_batch(
        "INSERT INTO sessions_fts(sessions_fts) VALUES('delete-all'); \
         INSERT INTO sessions_fts_trigram(sessions_fts_trigram) \
         VALUES('delete-all');",
    )?;
    let mut insert_fts = connection.prepare(
        "INSERT INTO sessions_fts (rowid, agent_name, session_id, title, \
         content) VALUES (?, ?, ?, ?, ?)",
    )?;
    let mut insert_trigram = connection.prepare(
        "INSERT INTO sessions_fts_trigram (rowid, agent_name, session_id, \
         title, content) VALUES (?, ?, ?, ?, ?)",
    )?;
    let mut surviving = connection.prepare(
        "SELECT s.fts_rowid, s.agent, s.session_id, c.title, c.content \
         FROM index_state s \
         JOIN session_content c ON c.fts_rowid = s.fts_rowid \
         ORDER BY s.fts_rowid",
    )?;
    let mut rows = surviving.query([])?;
    let max_workers =
        std::thread::available_parallelism().map_or(4, std::num::NonZero::get);
    let mut batch: Vec<(i64, String, String, String, String)> = Vec::new();
    let mut done = false;
    while !done {
        batch.clear();
        let mut batch_bytes = 0usize;
        loop {
            let Some(row) = rows.next()? else {
                done = true;
                break;
            };
            let title: String = row.get(3)?;
            let content: String = row.get(4)?;
            batch_bytes = batch_bytes
                .saturating_add(title.len())
                .saturating_add(content.len());
            batch.push((row.get(0)?, row.get(1)?, row.get(2)?, title, content));
            if batch_bytes >= REBUILD_BATCH_BYTES {
                break;
            }
        }
        if batch.is_empty() {
            break;
        }
        let workers = max_workers.min(batch.len());
        if workers <= 1 {
            let mut cjk_scratch = CjkScratch::default();
            let mut trigram_scratch = TrigramScratch::default();
            for (rowid, agent, session_id, title, content) in &batch {
                let cjk_title = cjk_scratch.encode(title);
                let cjk_content = cjk_scratch.encode(content);
                let trigram_title = trigram_scratch.encode(title);
                let trigram_content = trigram_scratch.encode(content);
                insert_fts.execute(params![
                    rowid,
                    agent,
                    session_id,
                    cjk_title,
                    cjk_content
                ])?;
                insert_trigram.execute(params![
                    rowid,
                    agent,
                    session_id,
                    trigram_title,
                    trigram_content
                ])?;
            }
            continue;
        }
        let next = std::sync::atomic::AtomicUsize::new(0);
        let batch_ref = &batch;
        std::thread::scope(|scope| -> crate::Result<()> {
            let (sender, receiver) = std::sync::mpsc::sync_channel(workers * 2);
            for _ in 0..workers {
                let sender = sender.clone();
                let next = &next;
                scope.spawn(move || {
                    let mut cjk_scratch = CjkScratch::default();
                    let mut trigram_scratch = TrigramScratch::default();
                    loop {
                        let idx = next
                            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let Some((rowid, agent, session_id, title, content)) =
                            batch_ref.get(idx)
                        else {
                            break;
                        };
                        let cjk_title = cjk_scratch.encode(title);
                        let cjk_content = cjk_scratch.encode(content);
                        let trigram_title = trigram_scratch.encode(title);
                        let trigram_content = trigram_scratch.encode(content);
                        if sender
                            .send((
                                idx,
                                (
                                    *rowid,
                                    agent.as_str(),
                                    session_id.as_str(),
                                    cjk_title,
                                    cjk_content,
                                    trigram_title,
                                    trigram_content,
                                ),
                            ))
                            .is_err()
                        {
                            break;
                        }
                    }
                });
            }
            drop(sender);
            // FTS5 flushes its pending segment whenever rowids arrive out of
            // order; draining in batch index order keeps rowids monotonic.
            let mut ready = std::collections::BTreeMap::new();
            let mut expected = 0usize;
            for (idx, encoded) in receiver {
                ready.insert(idx, encoded);
                while let Some((
                    rowid,
                    agent,
                    session_id,
                    cjk_title,
                    cjk_content,
                    trigram_title,
                    trigram_content,
                )) = ready.remove(&expected)
                {
                    expected += 1;
                    insert_fts.execute(params![
                        rowid,
                        agent,
                        session_id,
                        cjk_title,
                        cjk_content
                    ])?;
                    insert_trigram.execute(params![
                        rowid,
                        agent,
                        session_id,
                        trigram_title,
                        trigram_content
                    ])?;
                }
            }
            Ok(())
        })?;
    }
    Ok(())
}

fn run_expiry_cleanup(
    connection: &Connection,
    current: f64,
) -> crate::Result<()> {
    let cutoff = current - EXPIRY_SECONDS;
    let expired_count = usize::try_from(
        connection
            .query_row(
                "SELECT COUNT(*) FROM index_state WHERE last_seen_at < ?",
                [cutoff],
                |r| r.get::<_, i64>(0),
            )?
            .max(0),
    )
    .unwrap_or(usize::MAX);
    if expired_count > 0 {
        let total = usize::try_from(
            connection
                .query_row("SELECT COUNT(*) FROM index_state", [], |r| {
                    r.get::<_, i64>(0)
                })?
                .max(0),
        )
        .unwrap_or(usize::MAX);
        let remaining = total.saturating_sub(expired_count);
        if remaining == 0 {
            clear_all_tables(connection)?;
        } else if should_bulk_rebuild(expired_count, remaining) {
            connection.execute(
                "DELETE FROM session_facets WHERE fts_rowid IN \
                 (SELECT fts_rowid FROM index_state WHERE last_seen_at < ?)",
                [cutoff],
            )?;
            connection.execute(
                "DELETE FROM session_content WHERE fts_rowid IN \
                 (SELECT fts_rowid FROM index_state WHERE last_seen_at < ?)",
                [cutoff],
            )?;
            connection.execute(
                "DELETE FROM index_state WHERE last_seen_at < ?",
                [cutoff],
            )?;
            rebuild_fts_from_content(connection)?;
        } else {
            let expired: Vec<i64> = connection
                .prepare(
                    "SELECT fts_rowid FROM index_state WHERE last_seen_at < ?",
                )?
                .query_map([cutoff], |r| r.get(0))?
                .collect::<Result<_, _>>()?;
            delete_batch(connection, expired)?;
        }
    }
    connection.execute(
        "INSERT OR REPLACE INTO index_meta (key, value) VALUES \
         ('last_cleanup_at', ?)",
        [current],
    )?;
    Ok(())
}

fn delete_batch(
    connection: &Connection,
    mut rowids: Vec<i64>,
) -> crate::Result<()> {
    if rowids.is_empty() {
        return Ok(());
    }
    rowids.sort_unstable();
    rowids.dedup();
    for chunk in rowids.chunks(500) {
        let ph = vec!["?"; chunk.len()].join(", ");
        let params: Vec<&dyn rusqlite::ToSql> =
            chunk.iter().map(|id| id as &dyn rusqlite::ToSql).collect();
        connection.execute(
            &format!("DELETE FROM index_state WHERE fts_rowid IN ({ph})"),
            params.as_slice(),
        )?;
        connection.execute(
            &format!("DELETE FROM session_facets WHERE fts_rowid IN ({ph})"),
            params.as_slice(),
        )?;
        connection.execute(
            &format!("DELETE FROM session_content WHERE fts_rowid IN ({ph})"),
            params.as_slice(),
        )?;
    }
    let mut del_fts =
        connection.prepare("DELETE FROM sessions_fts WHERE rowid = ?")?;
    let mut del_trigram = connection
        .prepare("DELETE FROM sessions_fts_trigram WHERE rowid = ?")?;
    for rowid in rowids {
        del_fts.execute([rowid])?;
        del_trigram.execute([rowid])?;
    }
    Ok(())
}

struct TxGuard<'c> {
    conn: &'c Connection,
    active: bool,
}

impl Drop for TxGuard<'_> {
    fn drop(&mut self) {
        if self.active {
            let _ = self.conn.execute_batch("ROLLBACK");
        }
    }
}

struct ByteBudget {
    limit: usize,
    state: std::sync::Mutex<(usize, bool)>,
    cvar: std::sync::Condvar,
}

impl ByteBudget {
    const fn new(limit: usize) -> Self {
        Self {
            limit,
            state: std::sync::Mutex::new((0, false)),
            cvar: std::sync::Condvar::new(),
        }
    }

    fn acquire(&self, bytes: usize) -> Option<BudgetPermit<'_>> {
        let mut guard = self.state.lock().unwrap();
        while !guard.1
            && guard.0 > 0
            && guard.0.saturating_add(bytes) > self.limit
        {
            guard = self.cvar.wait(guard).unwrap();
        }
        if guard.1 {
            return None;
        }
        guard.0 = guard.0.saturating_add(bytes);
        drop(guard);
        Some(BudgetPermit {
            budget: self,
            bytes,
        })
    }

    fn release(&self, bytes: usize) {
        let mut guard = self.state.lock().unwrap();
        guard.0 = guard.0.saturating_sub(bytes);
        drop(guard);
        self.cvar.notify_all();
    }

    fn grow(&self, extra: usize) {
        if extra > 0 {
            let mut guard = self.state.lock().unwrap();
            guard.0 = guard.0.saturating_add(extra);
        }
    }

    fn cancel(&self) {
        let mut guard = self.state.lock().unwrap();
        guard.1 = true;
        drop(guard);
        self.cvar.notify_all();
    }
}

struct CancelBudget<'a>(&'a ByteBudget);

impl Drop for CancelBudget<'_> {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

struct BudgetPermit<'a> {
    budget: &'a ByteBudget,
    bytes: usize,
}

impl BudgetPermit<'_> {
    fn grow_to(&mut self, actual: usize) {
        if actual > self.bytes {
            self.budget.grow(actual - self.bytes);
            self.bytes = actual;
        }
    }

    fn disarm(mut self) -> usize {
        let bytes = self.bytes;
        self.bytes = 0;
        bytes
    }
}

impl Drop for BudgetPermit<'_> {
    fn drop(&mut self) {
        if self.bytes > 0 {
            self.budget.release(self.bytes);
        }
    }
}

impl SearchIndex {
    pub fn open() -> crate::Result<Self> {
        let path = sqlite_cache::cache_path("search-index.db")?;
        if crate::providers::registry::inside_source(&path)? {
            return Err(
                "Search index must be outside the Provider source directory"
                    .into(),
            );
        }
        Self::at(&path)
    }

    pub fn at(path: &Path) -> crate::Result<Self> {
        let mut connection = sqlite_cache::open(
            path,
            sqlite_cache::Options {
                busy_timeout: std::time::Duration::from_secs(5),
                cache_size: -16_000,
                empty_page_size: Some(16_384),
                schema_version: SCHEMA_VERSION,
            },
            schema_valid,
            |transaction| {
                transaction.execute_batch(
                    "DROP TABLE IF EXISTS sessions_fts; DROP TABLE IF EXISTS \
                     sessions_fts_trigram; DROP TABLE IF EXISTS \
                     session_content; DROP TABLE IF EXISTS session_facets; \
                     DROP TABLE IF EXISTS index_state; DROP TABLE IF EXISTS \
                     index_meta;",
                )?;
                transaction.execute_batch(concat!(
                    "CREATE TABLE index_state (\n",
                    "    fts_rowid INTEGER PRIMARY KEY AUTOINCREMENT,\n",
                    "    agent TEXT NOT NULL, session_id TEXT NOT NULL,\n",
                    "    source_path TEXT NOT NULL, updated_signature TEXT \
                     NOT NULL,\n",
                    "    content_hash BLOB NOT NULL, content_bytes INTEGER \
                     NOT NULL,\n",
                    "    indexed_at REAL NOT NULL,\n",
                    "    last_seen_at REAL NOT NULL, session_updated_at REAL \
                     NOT NULL,\n",
                    "    session_created_at REAL NOT NULL,\n",
                    "    UNIQUE (agent, session_id));\n",
                    "CREATE INDEX index_state_last_seen_idx ON \
                     index_state(last_seen_at);\n",
                    "CREATE TABLE session_content (\n",
                    "    fts_rowid INTEGER PRIMARY KEY,\n",
                    "    title TEXT NOT NULL, content TEXT NOT NULL);\n",
                    "CREATE TABLE session_facets (\n",
                    "    fts_rowid INTEGER PRIMARY KEY,\n",
                    "    has_error INTEGER NOT NULL,\n",
                    "    has_subagent INTEGER NOT NULL,\n",
                    "    files_json TEXT NOT NULL,\n",
                    "    models_json TEXT NOT NULL);\n",
                    "CREATE TABLE index_meta (\n",
                    "    key TEXT PRIMARY KEY, value REAL NOT NULL);\n",
                    "CREATE VIRTUAL TABLE sessions_fts USING fts5(\n",
                    "    agent_name UNINDEXED, session_id UNINDEXED, title, \
                     content,\n",
                    "    content='', contentless_delete=1, detail=column,\n",
                    "    tokenize='ascii');\n",
                    "CREATE VIRTUAL TABLE sessions_fts_trigram USING fts5(\n",
                    "    agent_name UNINDEXED, session_id UNINDEXED, title, \
                     content,\n",
                    "    content='', contentless_delete=1, detail=column,\n",
                    "    tokenize='ascii');\n",
                    "INSERT INTO sessions_fts(sessions_fts, rank) \
                     VALUES('pgsz', 16384);\n",
                    "INSERT INTO sessions_fts_trigram(sessions_fts_trigram, \
                     rank) VALUES('pgsz', 16384);\n",
                    "PRAGMA user_version = 7;",
                ))
            },
        )
        .map_err(|error| -> crate::Error {
            match error {
                OpenError::CreateParentDir { path, source } => {
                    crate::storage::source_io::Error::native(&path, &source)
                        .into()
                }
                OpenError::Sqlite(error) => error.into(),
            }
        })?;
        let current = now();
        if last_cleanup_at(&connection)?
            .is_none_or(|ts| current - ts >= DAY_SECONDS)
        {
            let transaction = connection.transaction_with_behavior(
                rusqlite::TransactionBehavior::Immediate,
            )?;
            if last_cleanup_at(&transaction)?
                .is_none_or(|ts| current - ts >= DAY_SECONDS)
            {
                run_expiry_cleanup(&transaction, current)?;
            }
            transaction.commit()?;
        }
        Ok(Self { connection })
    }

    pub fn clear(&mut self, provider: &str) -> crate::Result<()> {
        self.clear_many(&[provider])
    }

    pub fn clear_many(&mut self, providers: &[&str]) -> crate::Result<()> {
        if providers.is_empty() {
            return Ok(());
        }
        let mut unique: Vec<&str> = providers.to_vec();
        unique.sort_unstable();
        unique.dedup();
        let placeholders = vec!["?"; unique.len()].join(", ");
        let transaction = self.connection.transaction_with_behavior(
            rusqlite::TransactionBehavior::Immediate,
        )?;
        let to_delete = usize::try_from(
            transaction
                .query_row(
                    &format!(
                        "SELECT COUNT(*) FROM index_state WHERE agent IN \
                         ({placeholders})"
                    ),
                    rusqlite::params_from_iter(unique.iter().copied()),
                    |r| r.get::<_, i64>(0),
                )?
                .max(0),
        )
        .unwrap_or(usize::MAX);
        if to_delete == 0 {
            transaction.commit()?;
            return Ok(());
        }
        let has_remaining = transaction
            .query_row(
                &format!(
                    "SELECT 1 FROM index_state WHERE agent NOT IN \
                     ({placeholders}) LIMIT 1"
                ),
                rusqlite::params_from_iter(unique.iter().copied()),
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        if !has_remaining {
            clear_all_tables(&transaction)?;
            transaction.commit()?;
            return Ok(());
        }
        let total = usize::try_from(
            transaction
                .query_row("SELECT COUNT(*) FROM index_state", [], |r| {
                    r.get::<_, i64>(0)
                })?
                .max(0),
        )
        .unwrap_or(usize::MAX);
        let remaining = total.saturating_sub(to_delete);
        if should_bulk_rebuild(to_delete, remaining) {
            transaction.execute(
                &format!(
                    "DELETE FROM session_facets WHERE fts_rowid IN \
                     (SELECT fts_rowid FROM index_state WHERE agent IN \
                     ({placeholders}))"
                ),
                rusqlite::params_from_iter(unique.iter().copied()),
            )?;
            transaction.execute(
                &format!(
                    "DELETE FROM session_content WHERE fts_rowid IN \
                     (SELECT fts_rowid FROM index_state WHERE agent IN \
                     ({placeholders}))"
                ),
                rusqlite::params_from_iter(unique.iter().copied()),
            )?;
            transaction.execute(
                &format!(
                    "DELETE FROM index_state WHERE agent IN ({placeholders})"
                ),
                rusqlite::params_from_iter(unique.iter().copied()),
            )?;
            rebuild_fts_from_content(&transaction)?;
        } else {
            let mut select = transaction.prepare(&format!(
                "SELECT fts_rowid FROM index_state WHERE agent IN \
                 ({placeholders})"
            ))?;
            let rows: Vec<i64> = select
                .query_map(
                    rusqlite::params_from_iter(unique.iter().copied()),
                    |r| r.get(0),
                )?
                .collect::<Result<_, _>>()?;
            drop(select);
            delete_batch(&transaction, rows)?;
        }
        transaction.commit()?;
        Ok(())
    }

    pub fn update(
        &mut self,
        info: &ProviderInfo,
        provider: &dyn Provider,
        sessions: &[Session],
        zh: bool,
        warnings: &mut impl Write,
    ) -> crate::Result<(usize, Vec<String>)> {
        let mut results = self.update_groups(
            &[IndexGroup {
                info,
                provider,
                sessions,
            }],
            zh,
            warnings,
        )?;
        Ok(results.pop().unwrap_or_default())
    }

    pub fn update_groups(
        &mut self,
        groups: &[IndexGroup<'_>],
        zh: bool,
        warnings: &mut impl Write,
    ) -> crate::Result<Vec<(usize, Vec<String>)>> {
        self.update_groups_with_usage(groups, None, zh, warnings)
    }

    #[allow(
        clippy::cast_precision_loss,
        clippy::too_many_lines,
        reason = "The shared SQLite schema stores timestamps as floating-point seconds"
    )]
    pub fn update_groups_with_usage(
        &mut self,
        groups: &[IndexGroup<'_>],
        usage_cache: Option<&mut UsageCache>,
        zh: bool,
        warnings: &mut impl Write,
    ) -> crate::Result<Vec<(usize, Vec<String>)>> {
        if groups.is_empty() {
            return Ok(Vec::new());
        }
        let observed = now();
        let collect_usage = usage_cache.is_some();
        let mut stat_cache = HashMap::new();
        let mut indexed_by_group: Vec<HashSet<String>> =
            Vec::with_capacity(groups.len());
        let mut pending: Vec<PendingSession<'_>> = Vec::new();
        let mut load_stmt = self.connection.prepare(
            "SELECT session_id, updated_signature, last_seen_at, content_hash \
             FROM index_state WHERE agent = ?",
        )?;
        let mut stale_stmt = self.connection.prepare(
            "UPDATE index_state SET last_seen_at = ? WHERE agent = ? AND \
             last_seen_at < ? AND session_id IN (SELECT value FROM \
             json_each(?))",
        )?;
        for (g, group) in groups.iter().enumerate() {
            let indexed: HashMap<String, (String, f64, Option<[u8; 32]>)> =
                load_stmt
                    .query_map([group.info.name], |r| {
                        let hash: Vec<u8> = r.get(3)?;
                        Ok((
                            r.get(0)?,
                            (r.get(1)?, r.get(2)?, hash.try_into().ok()),
                        ))
                    })?
                    .collect::<Result<_, _>>()?;
            // Rows expire after 30 unseen days. Skipping the UPDATE when no
            // row is stale avoids acquiring a SQLite write lock on warm searches.
            let stale_seen: Vec<&str> = group
                .sessions
                .iter()
                .filter_map(|session| {
                    indexed
                        .get(&session.id)
                        .is_some_and(|&(_, last_seen, _)| {
                            last_seen < observed - DAY_SECONDS
                        })
                        .then_some(session.id.as_str())
                })
                .collect();
            if !stale_seen.is_empty() {
                stale_stmt.execute(params![
                    observed,
                    group.info.name,
                    observed - DAY_SECONDS,
                    serde_json::to_string(&stale_seen)?
                ])?;
            }
            let start_len = pending.len();
            for session in group.sessions {
                let base_signature = SessionSignal::new_with_cache(
                    group.provider,
                    session,
                    &mut stat_cache,
                )
                .signature();
                let mut signature = base_signature.clone();
                if let Some(version) = parser_signature_version(group.info.name)
                {
                    signature.push_str(version);
                }
                let existing = indexed.get(&session.id);
                if existing.is_none_or(|(old_sig, _, _)| *old_sig != signature)
                {
                    let size = stat_cache
                        .get(&session.source_path)
                        .and_then(|entry| entry.2)
                        .unwrap_or(0);
                    let usage_fp = if collect_usage {
                        fingerprint_from_signal(&base_signature)
                    } else {
                        String::new()
                    };
                    pending.push(PendingSession {
                        group: g,
                        session,
                        signature,
                        usage_fp,
                        size,
                        known_content_hash: existing
                            .and_then(|(_, _, hash)| *hash),
                    });
                }
            }
            let group_pending = pending.len() - start_len;
            if group_pending >= 10 {
                writeln!(
                    warnings,
                    "{}",
                    t(
                        "INDEX_UPDATE_PROGRESS",
                        zh,
                        &[
                            ("agent", group.info.display_name.into()),
                            ("count", group_pending.to_string())
                        ]
                    )
                )?;
            }
            indexed_by_group.push(indexed.into_keys().collect());
        }
        drop(load_stmt);
        drop(stale_stmt);
        if pending.is_empty() {
            return Ok(vec![(0, Vec::new()); groups.len()]);
        }
        let mut seen_keys = HashSet::with_capacity(pending.len());
        let has_duplicates = pending.iter().any(|item| {
            !seen_keys.insert((item.group, item.session.id.as_str()))
        });
        let mut path_counts: HashMap<&Path, usize> = HashMap::new();
        for item in &pending {
            *path_counts
                .entry(item.session.source_path.as_path())
                .or_insert(0) += 1;
        }
        let estimated_bytes: Vec<usize> = pending
            .iter()
            .map(|item| {
                let shared = path_counts
                    .get(item.session.source_path.as_path())
                    .copied()
                    .unwrap_or(1);
                estimate_session_bytes(
                    &item.session.source_path,
                    item.size,
                    shared,
                )
            })
            .collect();
        let mut dispatch: Vec<usize> = (0..pending.len()).collect();
        if !has_duplicates {
            dispatch.sort_by(|&a, &b| pending[b].size.cmp(&pending[a].size));
        }
        let mut added = vec![0usize; groups.len()];
        let mut failed_by_idx: Vec<(usize, usize, String)> = Vec::new();
        let mut diags_by_idx: Vec<(
            usize,
            Vec<crate::providers::contract::RecoverableDiagnostic>,
        )> = Vec::new();
        let mut usage_entries: Vec<UsageCacheEntry> = Vec::new();
        let workers = if has_duplicates {
            1
        } else {
            std::thread::available_parallelism()
                .map_or(4, std::num::NonZero::get)
                .min(pending.len())
        };
        let next = std::sync::atomic::AtomicUsize::new(0);
        let budget = ByteBudget::new(BATCH_BYTES);
        let conn = &mut self.connection;
        std::thread::scope(|scope| -> crate::Result<()> {
            let _cancel = CancelBudget(&budget);
            let (sender, receiver) = std::sync::mpsc::sync_channel(workers * 2);
            for _ in 0..workers {
                let sender = sender.clone();
                let next = &next;
                let budget = &budget;
                let pending = &pending;
                let dispatch = &dispatch;
                let estimated_bytes = &estimated_bytes;
                scope.spawn(move || {
                    let mut trigram_scratch = TrigramScratch::default();
                    let mut cjk_scratch = CjkScratch::default();
                    loop {
                        let pos = next
                            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let Some(&idx) = dispatch.get(pos) else {
                            break;
                        };
                        let Some(mut permit) =
                            budget.acquire(estimated_bytes[idx])
                        else {
                            break;
                        };
                        let item = &pending[idx];
                        let g = item.group;
                        let session = item.session;
                        let mut diagnostics = Vec::new();
                        let prepared = groups[g]
                            .provider
                            .read(session, zh, &mut |d| {
                                diagnostics.push(d);
                                Ok(())
                            })
                            .map(|data| {
                                let raw =
                                    crate::query::transcript::searchable(&data);
                                let hash = content_hash(&session.title, &raw);
                                let content_bytes = i64::try_from(
                                    session
                                        .title
                                        .len()
                                        .saturating_add(raw.len()),
                                )
                                .unwrap_or(i64::MAX);
                                let skip_encode = !has_duplicates
                                    && item
                                        .known_content_hash
                                        .is_some_and(|prev| prev == hash);
                                let (
                                    cjk_title,
                                    cjk_content,
                                    trigram_title,
                                    trigram_content,
                                ) = if skip_encode {
                                    (
                                        String::new(),
                                        String::new(),
                                        String::new(),
                                        String::new(),
                                    )
                                } else {
                                    (
                                        cjk_scratch.encode(&session.title),
                                        cjk_scratch.encode(&raw),
                                        trigram_scratch.encode(&session.title),
                                        trigram_scratch.encode(&raw),
                                    )
                                };
                                let facets = SessionFacets::extract(
                                    groups[g].info.name,
                                    session,
                                    &data,
                                );
                                let usage = collect_usage.then(|| {
                                    SessionUsage::from_session_data(
                                        &data,
                                        &session.model,
                                    )
                                });
                                PreparedText {
                                    raw,
                                    hash,
                                    content_bytes,
                                    encoded: !skip_encode,
                                    cjk_title,
                                    cjk_content,
                                    trigram_title,
                                    trigram_content,
                                    facets,
                                    usage,
                                }
                            });
                        if let Ok(ref prepared) = prepared {
                            let actual = prepared.raw.len()
                                + prepared.cjk_title.len()
                                + prepared.cjk_content.len()
                                + prepared.trigram_title.len()
                                + prepared.trigram_content.len();
                            permit.grow_to(actual);
                        }
                        let reserved = permit.disarm();
                        if sender
                            .send((idx, reserved, prepared, diagnostics))
                            .is_err()
                        {
                            budget.release(reserved);
                            break;
                        }
                    }
                });
            }
            drop(sender);
            let mut batch_bytes = 0usize;
            let mut in_tx = false;
            let mut tx_guard = TxGuard {
                conn,
                active: false,
            };
            let mut select_latest = conn.prepare(
                "SELECT updated_signature, fts_rowid, indexed_at, \
                 content_hash, last_seen_at FROM index_state WHERE \
                 agent = ? AND session_id = ?",
            )?;
            let mut update_state = conn.prepare(
                "UPDATE index_state SET source_path = ?, \
                 updated_signature = ?, content_hash = ?, content_bytes = ?, \
                 indexed_at = ?, last_seen_at = MAX(last_seen_at, ?), \
                 session_updated_at = ?, session_created_at = ? WHERE \
                 fts_rowid = ?",
            )?;
            let mut insert_state = conn.prepare(
                "INSERT INTO index_state (agent, session_id, \
                 source_path, updated_signature, content_hash, \
                 content_bytes, indexed_at, last_seen_at, \
                 session_updated_at, session_created_at) VALUES (?, ?, ?, ?, \
                 ?, ?, ?, ?, ?, ?)",
            )?;
            let mut insert_content = conn.prepare(
                "INSERT INTO session_content (fts_rowid, title, \
                 content) VALUES (?, ?, ?)",
            )?;
            let mut upsert_facets = conn.prepare(
                "INSERT OR REPLACE INTO session_facets (fts_rowid, \
                 has_error, has_subagent, files_json, models_json) \
                 VALUES (?, ?, ?, ?, ?)",
            )?;
            let mut del_state =
                conn.prepare("DELETE FROM index_state WHERE fts_rowid = ?")?;
            let mut del_facets =
                conn.prepare("DELETE FROM session_facets WHERE fts_rowid = ?")?;
            let mut del_content = conn
                .prepare("DELETE FROM session_content WHERE fts_rowid = ?")?;
            let mut del_fts =
                conn.prepare("DELETE FROM sessions_fts WHERE rowid = ?")?;
            let mut del_trigram = conn
                .prepare("DELETE FROM sessions_fts_trigram WHERE rowid = ?")?;
            let mut insert_fts = conn.prepare(
                "INSERT INTO sessions_fts (rowid, agent_name, \
                 session_id, title, content) VALUES (?, ?, ?, ?, ?)",
            )?;
            let mut insert_trigram = conn.prepare(
                "INSERT INTO sessions_fts_trigram (rowid, agent_name, \
                 session_id, title, content) VALUES (?, ?, ?, ?, ?)",
            )?;
            let mut fallback_cjk: Option<CjkScratch> = None;
            let mut fallback_trigram: Option<TrigramScratch> = None;
            // Buffer FTS5 inserts until batch commit only when the batch can
            // delete existing rows; pure cold inserts stream inline to overlap
            // FTS5 indexing with parallel worker encoding.
            let defer_fts = has_duplicates
                || pending.iter().any(|item| item.known_content_hash.is_some());
            let mut pending_fts: Vec<PendingFtsRow> = Vec::new();
            let mut pending_fts_bytes = 0usize;
            for (idx, reserved, prepared, diagnostics) in receiver {
                let _release = BudgetPermit {
                    budget: &budget,
                    bytes: reserved,
                };
                if !diagnostics.is_empty() {
                    diags_by_idx.push((idx, diagnostics));
                }
                if !in_tx {
                    tx_guard.conn.execute_batch("BEGIN IMMEDIATE")?;
                    tx_guard.active = true;
                    in_tx = true;
                }
                let step = (|| -> crate::Result<()> {
                    let item = &pending[idx];
                    let g = item.group;
                    let session = item.session;
                    let signature = &item.signature;
                    let usage_fp = &item.usage_fp;
                    let info = groups[g].info;
                    let latest = select_latest
                        .query_row(params![info.name, session.id], |r| {
                            Ok(IndexedRow {
                                signature: r.get(0)?,
                                rowid: r.get(1)?,
                                observed: r.get(2)?,
                                content_hash: r.get(3)?,
                                last_seen_at: r.get(4)?,
                            })
                        })
                        .optional()?;
                    if latest.as_ref().is_some_and(|row| {
                        row.signature == *signature || row.observed > observed
                    }) || (latest.is_none()
                        && indexed_by_group[g].contains(&session.id))
                    {
                        return Ok(());
                    }
                    let Ok(prepared) = prepared else {
                        if let Some(row) = latest {
                            del_state.execute([row.rowid])?;
                            del_facets.execute([row.rowid])?;
                            del_content.execute([row.rowid])?;
                            if let Some(pos) = pending_fts
                                .iter()
                                .position(|queued| queued.rowid == row.rowid)
                            {
                                pending_fts.remove(pos);
                            } else {
                                del_fts.execute([row.rowid])?;
                                del_trigram.execute([row.rowid])?;
                            }
                        }
                        failed_by_idx.push((idx, g, session.id.clone()));
                        return Ok(());
                    };
                    let doc_bytes = prepared.raw.len()
                        + prepared.cjk_title.len()
                        + prepared.cjk_content.len()
                        + prepared.trigram_title.len()
                        + prepared.trigram_content.len();
                    let (rowid, changed) = if let Some(row) = latest {
                        let unchanged = row.content_hash.as_slice()
                            == prepared.hash.as_slice();
                        if unchanged {
                            update_state.execute(params![
                                crate::storage::source_io::path_text(
                                    &session.source_path
                                ),
                                signature,
                                prepared.hash.as_slice(),
                                prepared.content_bytes,
                                observed,
                                observed,
                                session.updated_at.as_microsecond() as f64
                                    / 1e6,
                                session.created_at.as_microsecond() as f64
                                    / 1e6,
                                row.rowid
                            ])?;
                            (row.rowid, false)
                        } else {
                            del_state.execute([row.rowid])?;
                            del_facets.execute([row.rowid])?;
                            del_content.execute([row.rowid])?;
                            if let Some(pos) = pending_fts
                                .iter()
                                .position(|queued| queued.rowid == row.rowid)
                            {
                                pending_fts.remove(pos);
                            } else {
                                del_fts.execute([row.rowid])?;
                                del_trigram.execute([row.rowid])?;
                            }
                            insert_state.execute(params![
                                info.name,
                                session.id,
                                crate::storage::source_io::path_text(
                                    &session.source_path
                                ),
                                signature,
                                prepared.hash.as_slice(),
                                prepared.content_bytes,
                                observed,
                                row.last_seen_at.max(observed),
                                session.updated_at.as_microsecond() as f64
                                    / 1e6,
                                session.created_at.as_microsecond() as f64
                                    / 1e6
                            ])?;
                            (tx_guard.conn.last_insert_rowid(), true)
                        }
                    } else {
                        insert_state.execute(params![
                            info.name,
                            session.id,
                            crate::storage::source_io::path_text(
                                &session.source_path
                            ),
                            signature,
                            prepared.hash.as_slice(),
                            prepared.content_bytes,
                            observed,
                            observed,
                            session.updated_at.as_microsecond() as f64 / 1e6,
                            session.created_at.as_microsecond() as f64 / 1e6
                        ])?;
                        (tx_guard.conn.last_insert_rowid(), true)
                    };
                    let files_json =
                        serde_json::to_string(&prepared.facets.files)?;
                    let models_json =
                        serde_json::to_string(&prepared.facets.models)?;
                    upsert_facets.execute(params![
                        rowid,
                        i64::from(prepared.facets.has_error),
                        i64::from(prepared.facets.has_subagent),
                        files_json,
                        models_json
                    ])?;
                    if changed {
                        let (
                            cjk_title,
                            cjk_content,
                            trigram_title,
                            trigram_content,
                        ) = if prepared.encoded {
                            (
                                prepared.cjk_title,
                                prepared.cjk_content,
                                prepared.trigram_title,
                                prepared.trigram_content,
                            )
                        } else {
                            let cjk = fallback_cjk
                                .get_or_insert_with(CjkScratch::default);
                            let tri = fallback_trigram
                                .get_or_insert_with(TrigramScratch::default);
                            (
                                cjk.encode(&session.title),
                                cjk.encode(&prepared.raw),
                                tri.encode(&session.title),
                                tri.encode(&prepared.raw),
                            )
                        };
                        insert_content.execute(params![
                            rowid,
                            session.title,
                            prepared.raw
                        ])?;
                        if defer_fts {
                            pending_fts_bytes = pending_fts_bytes
                                .saturating_add(cjk_title.len())
                                .saturating_add(cjk_content.len())
                                .saturating_add(trigram_title.len())
                                .saturating_add(trigram_content.len());
                            pending_fts.push(PendingFtsRow {
                                rowid,
                                agent: info.name,
                                session_id: session.id.clone(),
                                cjk_title,
                                cjk_content,
                                trigram_title,
                                trigram_content,
                            });
                        } else {
                            insert_fts.execute(params![
                                rowid,
                                info.name,
                                session.id,
                                cjk_title,
                                cjk_content
                            ])?;
                            insert_trigram.execute(params![
                                rowid,
                                info.name,
                                session.id,
                                trigram_title,
                                trigram_content
                            ])?;
                        }
                    }
                    if let Some(usage) = prepared.usage {
                        usage_entries.push(UsageCacheEntry {
                            provider: info.name.to_owned(),
                            session_id: session.id.clone(),
                            fingerprint: usage_fp.clone(),
                            usage,
                        });
                    }
                    added[g] += 1;
                    batch_bytes += doc_bytes;
                    if batch_bytes >= BATCH_BYTES
                        || pending_fts_bytes >= BATCH_BYTES / 2
                    {
                        for row in std::mem::take(&mut pending_fts) {
                            insert_fts.execute(params![
                                row.rowid,
                                row.agent,
                                row.session_id,
                                row.cjk_title,
                                row.cjk_content
                            ])?;
                            insert_trigram.execute(params![
                                row.rowid,
                                row.agent,
                                row.session_id,
                                row.trigram_title,
                                row.trigram_content
                            ])?;
                        }
                        pending_fts_bytes = 0;
                        tx_guard.conn.execute_batch("COMMIT")?;
                        tx_guard.active = false;
                        in_tx = false;
                        batch_bytes = 0;
                    }
                    Ok(())
                })();
                if let Err(err) = step {
                    budget.cancel();
                    return Err(err);
                }
            }
            if in_tx {
                for row in pending_fts {
                    insert_fts.execute(params![
                        row.rowid,
                        row.agent,
                        row.session_id,
                        row.cjk_title,
                        row.cjk_content
                    ])?;
                    insert_trigram.execute(params![
                        row.rowid,
                        row.agent,
                        row.session_id,
                        row.trigram_title,
                        row.trigram_content
                    ])?;
                }
                tx_guard.conn.execute_batch("COMMIT")?;
                tx_guard.active = false;
            }
            Ok(())
        })?;
        if let Some(cache) = usage_cache {
            cache.put_batch(&usage_entries);
        }
        diags_by_idx.sort_by_key(|(idx, _)| *idx);
        for (_, diagnostics) in diags_by_idx {
            for diagnostic in &diagnostics {
                writeln!(
                    warnings,
                    "{}",
                    crate::output::diagnostics::record_warning(diagnostic, zh)
                )?;
            }
        }
        failed_by_idx.sort_by_key(|(idx, _, _)| *idx);
        let mut failed_by_group: Vec<Vec<String>> =
            vec![Vec::new(); groups.len()];
        for (_, g, id) in failed_by_idx {
            failed_by_group[g].push(id);
        }
        for (g, failed) in failed_by_group.iter().enumerate() {
            if !failed.is_empty() {
                writeln!(
                    warnings,
                    "{}",
                    crate::output::i18n::terminal(
                        "WARN_INDEX_SKIPPED_SESSIONS",
                        zh,
                        &[
                            ("agent", groups[g].info.display_name.into()),
                            ("count", failed.len().to_string()),
                            (
                                "examples",
                                failed
                                    .iter()
                                    .take(3)
                                    .cloned()
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            )
                        ]
                    )
                )?;
            }
        }
        Ok(added.into_iter().zip(failed_by_group).collect())
    }

    pub fn filter_facets(
        &self,
        query: &Query,
        keys: &HashSet<(String, String)>,
    ) -> crate::Result<HashSet<(String, String)>> {
        if keys.is_empty() {
            return Ok(HashSet::new());
        }
        if !query.has_facets() {
            return Ok(keys.clone());
        }
        let mut predicates = Vec::new();
        if query.requires_error() {
            predicates.push("f.has_error = 1");
        }
        if query.requires_subagent() {
            predicates.push("f.has_subagent = 1");
        }
        let facet_clause = if predicates.is_empty() {
            String::new()
        } else {
            format!(" AND {}", predicates.join(" AND "))
        };
        let sql = format!(
            "SELECT s.agent, s.session_id, f.files_json, f.models_json \
             FROM index_state s JOIN session_facets f ON f.fts_rowid = \
             s.fts_rowid WHERE s.agent = ? AND s.session_id IN \
             (SELECT value FROM json_each(?)){facet_clause}"
        );
        let mut statement = self.connection.prepare(&sql)?;
        let mut matched = HashSet::new();
        for (agent, ids) in group_keys_by_agent(keys) {
            let ids_json = serde_json::to_string(&ids)?;
            let mut rows = statement.query(params![agent, ids_json])?;
            while let Some(row) = rows.next()? {
                if row_matches_json_facets(
                    query,
                    row.get_ref(2)?.as_str()?,
                    row.get_ref(3)?.as_str()?,
                )? {
                    matched.insert((row.get(0)?, row.get(1)?));
                }
            }
        }
        Ok(matched)
    }

    pub fn search(
        &self,
        query: &TextQuery,
        keys: &HashSet<(String, String)>,
    ) -> crate::Result<Vec<SearchResult>> {
        self.search_impl(query, None, keys, None, None)
    }

    pub fn search_with_facets(
        &self,
        text: &TextQuery,
        query: &Query,
        keys: &HashSet<(String, String)>,
    ) -> crate::Result<Vec<SearchResult>> {
        self.search_with_facets_and_times(text, query, keys, None)
    }

    pub fn search_with_facets_and_times(
        &self,
        text: &TextQuery,
        query: &Query,
        keys: &HashSet<(String, String)>,
        exact_times: Option<&ExactTimes<'_>>,
    ) -> crate::Result<Vec<SearchResult>> {
        let facets = query.has_facets().then_some(query);
        let early_stop =
            query.limit.filter(|_| query.roles.is_none()).map(|limit| {
                EarlyStopConfig {
                    limit,
                    mode: query.mode,
                }
            });
        self.search_impl(text, facets, keys, early_stop, exact_times)
    }

    fn search_impl(
        &self,
        query: &TextQuery,
        facets: Option<&Query>,
        keys: &HashSet<(String, String)>,
        early_stop: Option<EarlyStopConfig>,
        exact_times: Option<&ExactTimes<'_>>,
    ) -> crate::Result<Vec<SearchResult>> {
        if keys.is_empty() || early_stop.is_some_and(|cfg| cfg.limit == 0) {
            return Ok(Vec::new());
        }
        let snapshot = self.connection.unchecked_transaction()?;
        let plan = search_plan(query);
        let (candidates, matched_docs) = match &plan {
            SearchPlan::Fallback => {
                let results = if let Some(facet_query) = facets {
                    let filtered = self.filter_facets(facet_query, keys)?;
                    if filtered.is_empty() {
                        Vec::new()
                    } else if let Some(cfg) = early_stop {
                        self.literal_search_limited(
                            query,
                            &filtered,
                            cfg,
                            exact_times,
                        )?
                    } else {
                        self.literal_search(query, &filtered)?
                    }
                } else if let Some(cfg) = early_stop {
                    self.literal_search_limited(query, keys, cfg, exact_times)?
                } else {
                    self.literal_search(query, keys)?
                };
                snapshot.commit()?;
                return Ok(results);
            }
            SearchPlan::Cjk(expression) => {
                self.single_fts_candidates("sessions_fts", expression, keys)?
            }
            SearchPlan::Trigram(expression) => self.single_fts_candidates(
                "sessions_fts_trigram",
                expression,
                keys,
            )?,
            SearchPlan::Both { cjk, trigram } => {
                self.mixed_fts_candidates(cjk, trigram, keys)?
            }
        };
        if candidates.is_empty() {
            snapshot.commit()?;
            return Ok(Vec::new());
        }
        let total_docs = usize::try_from(
            snapshot
                .query_row("SELECT COUNT(*) FROM index_state", [], |r| {
                    r.get::<_, i64>(0)
                })?
                .max(0),
        )
        .unwrap_or(usize::MAX);

        if let Some(cfg) = early_stop
            && candidates.len() > cfg.limit
        {
            let results = search_fts_early_stop(
                &snapshot,
                query,
                &plan,
                facets,
                candidates,
                total_docs,
                matched_docs,
                cfg,
                exact_times,
            )?;
            snapshot.commit()?;
            return Ok(results);
        }

        let mut facet_stmt = facets
            .map(|_| {
                snapshot.prepare(
                    "SELECT has_error, has_subagent, files_json, models_json \
                     FROM session_facets WHERE fts_rowid = ?",
                )
            })
            .transpose()?;
        let mut text = snapshot.prepare(
            "SELECT title, content FROM session_content WHERE fts_rowid = ?",
        )?;
        let mut scored = Vec::with_capacity(candidates.len());
        for candidate in candidates {
            if let (Some(facet_query), Some(stmt)) =
                (facets, facet_stmt.as_mut())
                && !rowid_matches_facets(stmt, candidate.rowid, facet_query)?
            {
                continue;
            }
            let Some((title, content)) = text
                .query_row([candidate.rowid], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })
                .optional()?
            else {
                continue;
            };
            let Some(evidence) = query.find(&[&title, &content]) else {
                continue;
            };
            let score = candidate_score(
                total_docs,
                matched_docs,
                candidate.content_bytes,
                evidence.title_matches,
            );
            scored.push((
                score,
                candidate.updated_at,
                candidate.created_at,
                SearchResult {
                    provider: candidate.provider,
                    id: candidate.id,
                    snippet: evidence.snippet,
                    rank: -score,
                },
            ));
        }
        drop(text);
        drop(facet_stmt);
        snapshot.commit()?;
        scored.sort_by(|a, b| {
            a.0.total_cmp(&b.0)
                .then_with(|| b.1.total_cmp(&a.1))
                .then_with(|| b.2.total_cmp(&a.2))
                .then_with(|| a.3.provider.cmp(&b.3.provider))
                .then_with(|| a.3.id.cmp(&b.3.id))
        });
        Ok(scored.into_iter().map(|(_, _, _, result)| result).collect())
    }

    fn single_fts_candidates(
        &self,
        table: &str,
        expression: &str,
        keys: &HashSet<(String, String)>,
    ) -> crate::Result<(Vec<CandidateRow>, usize)> {
        let sql = format!(
            "SELECT s.agent, s.session_id, f.rowid, s.content_bytes, \
             s.session_updated_at, s.session_created_at \
             FROM {table} f JOIN index_state s ON s.fts_rowid = f.rowid \
             WHERE {table} MATCH ?"
        );
        let mut ranked = self.connection.prepare(&sql)?;
        let mut rows = ranked.query([expression])?;
        let mut out = Vec::new();
        let mut matched_docs = 0usize;
        while let Some(r) = rows.next()? {
            matched_docs += 1;
            let key = (r.get::<_, String>(0)?, r.get::<_, String>(1)?);
            if keys.contains(&key) {
                out.push(CandidateRow {
                    provider: key.0,
                    id: key.1,
                    rowid: r.get(2)?,
                    content_bytes: r.get(3)?,
                    updated_at: r.get(4)?,
                    created_at: r.get(5)?,
                });
            }
        }
        Ok((out, matched_docs))
    }

    fn mixed_fts_candidates(
        &self,
        cjk_expression: &str,
        trigram_expression: &str,
        keys: &HashSet<(String, String)>,
    ) -> crate::Result<(Vec<CandidateRow>, usize)> {
        let sql = "WITH cjk AS MATERIALIZED ( \
             SELECT rowid FROM sessions_fts WHERE sessions_fts MATCH ?1), \
             tri AS MATERIALIZED ( \
             SELECT rowid FROM sessions_fts_trigram \
             WHERE sessions_fts_trigram MATCH ?2) \
             SELECT s.agent, s.session_id, s.fts_rowid, s.content_bytes, \
             s.session_updated_at, s.session_created_at \
             FROM cjk JOIN tri ON tri.rowid = cjk.rowid JOIN \
             index_state s ON s.fts_rowid = cjk.rowid";
        let mut ranked = self.connection.prepare(sql)?;
        let mut rows =
            ranked.query(params![cjk_expression, trigram_expression])?;
        let mut out = Vec::new();
        let mut matched_docs = 0usize;
        while let Some(r) = rows.next()? {
            matched_docs += 1;
            let key = (r.get::<_, String>(0)?, r.get::<_, String>(1)?);
            if keys.contains(&key) {
                out.push(CandidateRow {
                    provider: key.0,
                    id: key.1,
                    rowid: r.get(2)?,
                    content_bytes: r.get(3)?,
                    updated_at: r.get(4)?,
                    created_at: r.get(5)?,
                });
            }
        }
        Ok((out, matched_docs))
    }

    fn literal_search(
        &self,
        query: &TextQuery,
        keys: &HashSet<(String, String)>,
    ) -> crate::Result<Vec<SearchResult>> {
        let mut results = Vec::new();
        let mut statement = self.connection.prepare(
            "SELECT s.agent, s.session_id, c.title, c.content FROM \
             index_state s JOIN session_content c ON c.fts_rowid = \
             s.fts_rowid WHERE s.agent = ? AND s.session_id IN \
             (SELECT value FROM json_each(?))",
        )?;
        for (agent, ids) in group_keys_by_agent(keys) {
            let ids_json = serde_json::to_string(&ids)?;
            let mut rows = statement.query(params![agent, ids_json])?;
            while let Some(row) = rows.next()? {
                let title = row.get_ref(2)?.as_str()?;
                let content = row.get_ref(3)?.as_str()?;
                if let Some(evidence) = query.find(&[title, content]) {
                    results.push(SearchResult {
                        provider: row.get(0)?,
                        id: row.get(1)?,
                        snippet: evidence.snippet,
                        rank: if evidence.title_matches { 1.0 } else { 0.0 },
                    });
                }
            }
        }
        Ok(results)
    }

    fn literal_search_limited(
        &self,
        query: &TextQuery,
        keys: &HashSet<(String, String)>,
        cfg: EarlyStopConfig,
        exact_times: Option<&ExactTimes<'_>>,
    ) -> crate::Result<Vec<SearchResult>> {
        if cfg.limit == 0 || keys.is_empty() {
            return Ok(Vec::new());
        }
        if cfg.mode == Mode::Phrase {
            let mut candidates: Vec<(String, String, i64, SortTime)> =
                Vec::with_capacity(keys.len());
            let mut stmt = self.connection.prepare(
                "SELECT s.agent, s.session_id, s.fts_rowid, \
                 s.session_updated_at, s.session_created_at \
                 FROM index_state s \
                 WHERE s.agent = ? AND s.session_id IN \
                 (SELECT value FROM json_each(?))",
            )?;
            for (agent, ids) in group_keys_by_agent(keys) {
                let ids_json = serde_json::to_string(&ids)?;
                let mut rows = stmt.query(params![agent, ids_json])?;
                while let Some(row) = rows.next()? {
                    let provider: String = row.get(0)?;
                    let id: String = row.get(1)?;
                    let rowid: i64 = row.get(2)?;
                    let time = SortTime::resolve(
                        &provider,
                        &id,
                        row.get(3)?,
                        row.get(4)?,
                        exact_times,
                    );
                    candidates.push((provider, id, rowid, time));
                }
            }
            drop(stmt);
            candidates.sort_by(|a, b| {
                cmp_time_desc(a.3, b.3)
                    .then_with(|| a.0.cmp(&b.0))
                    .then_with(|| a.1.cmp(&b.1))
            });
            let mut content_stmt = self.connection.prepare(
                "SELECT title, content FROM session_content WHERE fts_rowid = ?",
            )?;
            let mut heap: BinaryHeap<HeapMatch> =
                BinaryHeap::with_capacity(cfg.limit + 1);
            for (provider, id, rowid, time) in candidates {
                if heap.len() == cfg.limit
                    && let Some(worst) = heap.peek()
                    && strictly_worse_time_and_key(
                        time,
                        &provider,
                        &id,
                        worst.time,
                        &worst.result.provider,
                        &worst.result.id,
                    )
                {
                    break;
                }
                let Some((title, content)) = content_stmt
                    .query_row([rowid], |r| {
                        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                    })
                    .optional()?
                else {
                    continue;
                };
                if let Some(evidence) = query.find(&[&title, &content]) {
                    let entry = HeapMatch {
                        mode: Mode::Phrase,
                        time,
                        result: SearchResult {
                            provider,
                            id,
                            snippet: evidence.snippet,
                            rank: if evidence.title_matches {
                                1.0
                            } else {
                                0.0
                            },
                        },
                    };
                    push_top_k(&mut heap, cfg.limit, entry);
                }
            }
            let mut out = heap.into_vec();
            out.sort();
            return Ok(out.into_iter().map(|m| m.result).collect());
        }

        // Mode::Terms literal search ranks title hits (1.0) strictly above
        // body-only hits (0.0). Reading c.title without c.content avoids
        // loading SQLite overflow pages for non-matching sessions.
        let mut title_hits: Vec<HeapMatch> = Vec::new();
        let mut body_candidates: Vec<(String, String, i64, SortTime, String)> =
            Vec::new();
        let mut stmt = self.connection.prepare(
            "SELECT s.agent, s.session_id, s.fts_rowid, \
             s.session_updated_at, s.session_created_at, c.title \
             FROM index_state s JOIN session_content c ON c.fts_rowid = \
             s.fts_rowid WHERE s.agent = ? AND s.session_id IN \
             (SELECT value FROM json_each(?))",
        )?;
        for (agent, ids) in group_keys_by_agent(keys) {
            let ids_json = serde_json::to_string(&ids)?;
            let mut rows = stmt.query(params![agent, ids_json])?;
            while let Some(row) = rows.next()? {
                let provider: String = row.get(0)?;
                let id: String = row.get(1)?;
                let rowid: i64 = row.get(2)?;
                let time = SortTime::resolve(
                    &provider,
                    &id,
                    row.get(3)?,
                    row.get(4)?,
                    exact_times,
                );
                let title: String = row.get(5)?;
                if let Some(evidence) = query.find(&[&title]) {
                    title_hits.push(HeapMatch {
                        mode: Mode::Terms,
                        time,
                        result: SearchResult {
                            provider,
                            id,
                            snippet: evidence.snippet,
                            rank: 1.0,
                        },
                    });
                } else {
                    body_candidates.push((provider, id, rowid, time, title));
                }
            }
        }
        drop(stmt);
        title_hits.sort();
        if title_hits.len() >= cfg.limit {
            title_hits.truncate(cfg.limit);
            return Ok(title_hits.into_iter().map(|m| m.result).collect());
        }
        let need_body = cfg.limit - title_hits.len();
        body_candidates.sort_by(|a, b| {
            cmp_time_desc(a.3, b.3)
                .then_with(|| a.0.cmp(&b.0))
                .then_with(|| a.1.cmp(&b.1))
        });
        let mut content_stmt = self.connection.prepare(
            "SELECT content FROM session_content WHERE fts_rowid = ?",
        )?;
        let mut body_heap: BinaryHeap<HeapMatch> =
            BinaryHeap::with_capacity(need_body + 1);
        for (provider, id, rowid, time, title) in body_candidates {
            if body_heap.len() == need_body
                && let Some(worst) = body_heap.peek()
                && strictly_worse_time_and_key(
                    time,
                    &provider,
                    &id,
                    worst.time,
                    &worst.result.provider,
                    &worst.result.id,
                )
            {
                break;
            }
            let Some(content) = content_stmt
                .query_row([rowid], |r| r.get::<_, String>(0))
                .optional()?
            else {
                continue;
            };
            if let Some(evidence) = query.find(&[&title, &content]) {
                let entry = HeapMatch {
                    mode: Mode::Terms,
                    time,
                    result: SearchResult {
                        provider,
                        id,
                        snippet: evidence.snippet,
                        rank: 0.0,
                    },
                };
                push_top_k(&mut body_heap, need_body, entry);
            }
        }
        let mut body_out = body_heap.into_vec();
        body_out.sort();
        title_hits.extend(body_out);
        Ok(title_hits.into_iter().map(|m| m.result).collect())
    }
}

#[derive(Clone, Copy)]
struct EarlyStopConfig {
    limit: usize,
    mode: Mode,
}

#[derive(Clone, Copy)]
enum SortTime {
    Exact(i64, i64),
    Approx(f64, f64),
}

impl SortTime {
    fn resolve(
        provider: &str,
        id: &str,
        updated_at: f64,
        created_at: f64,
        exact_times: Option<&ExactTimes<'_>>,
    ) -> Self {
        if let Some(map) = exact_times
            && let Some(&(updated_us, created_us)) = map.get(&(provider, id))
        {
            return Self::Exact(updated_us, created_us);
        }
        Self::Approx(updated_at, created_at)
    }
}

fn cmp_time_desc(a: SortTime, b: SortTime) -> Ordering {
    match (a, b) {
        (SortTime::Exact(ua, ca), SortTime::Exact(ub, cb)) => {
            ub.cmp(&ua).then_with(|| cb.cmp(&ca))
        }
        (SortTime::Approx(ua, ca), SortTime::Approx(ub, cb)) => {
            ub.total_cmp(&ua).then_with(|| cb.total_cmp(&ca))
        }
        _ => Ordering::Equal,
    }
}

fn strictly_worse_time_and_key(
    cand_time: SortTime,
    cand_provider: &str,
    cand_id: &str,
    worst_time: SortTime,
    worst_provider: &str,
    worst_id: &str,
) -> bool {
    match (cand_time, worst_time) {
        (SortTime::Exact(_, _), SortTime::Exact(_, _)) => {
            cmp_time_desc(cand_time, worst_time)
                .then_with(|| cand_provider.cmp(worst_provider))
                .then_with(|| cand_id.cmp(worst_id))
                == Ordering::Greater
        }
        // as_microsecond() as f64 / 1e6 is monotone, so strict < guarantees
        // the exact Timestamp is strictly older even with 1-ULP collapse.
        (SortTime::Approx(cu, _), SortTime::Approx(wu, _)) => {
            cu.total_cmp(&wu) == Ordering::Less
        }
        _ => false,
    }
}

struct HeapMatch {
    mode: Mode,
    time: SortTime,
    result: SearchResult,
}

impl HeapMatch {
    fn cmp_key(&self, other: &Self) -> Ordering {
        let rank_ord = if self.mode == Mode::Terms {
            other.result.rank.total_cmp(&self.result.rank)
        } else {
            Ordering::Equal
        };
        rank_ord
            .then_with(|| cmp_time_desc(self.time, other.time))
            .then_with(|| self.result.provider.cmp(&other.result.provider))
            .then_with(|| self.result.id.cmp(&other.result.id))
    }
}

impl PartialEq for HeapMatch {
    fn eq(&self, other: &Self) -> bool {
        self.cmp_key(other) == Ordering::Equal
    }
}

impl Eq for HeapMatch {}

impl PartialOrd for HeapMatch {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for HeapMatch {
    fn cmp(&self, other: &Self) -> Ordering {
        self.cmp_key(other)
    }
}

fn push_top_k(heap: &mut BinaryHeap<HeapMatch>, k: usize, entry: HeapMatch) {
    if heap.len() < k {
        heap.push(entry);
    } else if let Some(worst) = heap.peek()
        && entry < *worst
    {
        heap.pop();
        heap.push(entry);
    }
}

fn rowid_matches_facets(
    facet_stmt: &mut rusqlite::Statement<'_>,
    rowid: i64,
    facet_query: &Query,
) -> crate::Result<bool> {
    let mut rows = facet_stmt.query([rowid])?;
    let Some(row) = rows.next()? else {
        return Ok(false);
    };
    let has_error: i64 = row.get(0)?;
    let has_subagent: i64 = row.get(1)?;
    Ok((!facet_query.requires_error() || has_error != 0)
        && (!facet_query.requires_subagent() || has_subagent != 0)
        && row_matches_json_facets(
            facet_query,
            row.get_ref(2)?.as_str()?,
            row.get_ref(3)?.as_str()?,
        )?)
}

fn single_fts_title_rowids(
    connection: &Connection,
    table: &str,
    expression: &str,
) -> crate::Result<HashSet<i64>> {
    let title_expr = format!("title : ({expression})");
    let sql = format!("SELECT rowid FROM {table} WHERE {table} MATCH ?");
    let mut stmt = connection.prepare(&sql)?;
    let mut rows = stmt.query([&title_expr])?;
    let mut out = HashSet::new();
    while let Some(r) = rows.next()? {
        out.insert(r.get(0)?);
    }
    Ok(out)
}

fn title_matching_rowids(
    connection: &Connection,
    plan: &SearchPlan,
) -> crate::Result<HashSet<i64>> {
    match plan {
        SearchPlan::Fallback => Ok(HashSet::new()),
        SearchPlan::Cjk(expr) => {
            single_fts_title_rowids(connection, "sessions_fts", expr)
        }
        SearchPlan::Trigram(expr) => {
            single_fts_title_rowids(connection, "sessions_fts_trigram", expr)
        }
        SearchPlan::Both { cjk, trigram } => {
            let cjk_ids =
                single_fts_title_rowids(connection, "sessions_fts", cjk)?;
            if cjk_ids.is_empty() {
                return Ok(cjk_ids);
            }
            let tri_ids = single_fts_title_rowids(
                connection,
                "sessions_fts_trigram",
                trigram,
            )?;
            Ok(cjk_ids
                .into_iter()
                .filter(|id| tri_ids.contains(id))
                .collect())
        }
    }
}

struct BoundedCandidate {
    cand: CandidateRow,
    time: SortTime,
    max_rank: f64,
}

#[allow(
    clippy::too_many_arguments,
    reason = "Early-stop search shares snapshot, FTS plan, scoring counts, and scope timestamps"
)]
fn search_fts_early_stop(
    snapshot: &Connection,
    query: &TextQuery,
    plan: &SearchPlan,
    facets: Option<&Query>,
    candidates: Vec<CandidateRow>,
    total_docs: usize,
    matched_docs: usize,
    cfg: EarlyStopConfig,
    exact_times: Option<&ExactTimes<'_>>,
) -> crate::Result<Vec<SearchResult>> {
    // FTS5 detail=column gives an exact superset of candidates that can earn
    // the 2x title weight, letting us bound every candidate's max rank tightly.
    let title_rowids = if cfg.mode == Mode::Terms {
        title_matching_rowids(snapshot, plan)?
    } else {
        HashSet::new()
    };

    let mut ordered: Vec<BoundedCandidate> = candidates
        .into_iter()
        .map(|cand| {
            let time = SortTime::resolve(
                &cand.provider,
                &cand.id,
                cand.updated_at,
                cand.created_at,
                exact_times,
            );
            let max_rank = if cfg.mode == Mode::Terms {
                let can_match_title = title_rowids.contains(&cand.rowid);
                -candidate_score(
                    total_docs,
                    matched_docs,
                    cand.content_bytes,
                    can_match_title,
                )
            } else {
                0.0
            };
            BoundedCandidate {
                cand,
                time,
                max_rank,
            }
        })
        .collect();

    ordered.sort_by(|a, b| {
        let rank_ord = if cfg.mode == Mode::Terms {
            b.max_rank.total_cmp(&a.max_rank)
        } else {
            Ordering::Equal
        };
        rank_ord
            .then_with(|| cmp_time_desc(a.time, b.time))
            .then_with(|| a.cand.provider.cmp(&b.cand.provider))
            .then_with(|| a.cand.id.cmp(&b.cand.id))
    });

    let mut facet_stmt = facets
        .map(|_| {
            snapshot.prepare(
                "SELECT has_error, has_subagent, files_json, models_json \
                 FROM session_facets WHERE fts_rowid = ?",
            )
        })
        .transpose()?;
    let mut text = snapshot.prepare(
        "SELECT title, content FROM session_content WHERE fts_rowid = ?",
    )?;
    let mut heap: BinaryHeap<HeapMatch> =
        BinaryHeap::with_capacity(cfg.limit + 1);

    for item in ordered {
        if heap.len() == cfg.limit
            && let Some(worst) = heap.peek()
        {
            let can_stop = if cfg.mode == Mode::Terms {
                match item.max_rank.total_cmp(&worst.result.rank) {
                    Ordering::Less => true,
                    Ordering::Equal => strictly_worse_time_and_key(
                        item.time,
                        &item.cand.provider,
                        &item.cand.id,
                        worst.time,
                        &worst.result.provider,
                        &worst.result.id,
                    ),
                    Ordering::Greater => false,
                }
            } else {
                strictly_worse_time_and_key(
                    item.time,
                    &item.cand.provider,
                    &item.cand.id,
                    worst.time,
                    &worst.result.provider,
                    &worst.result.id,
                )
            };
            if can_stop {
                break;
            }
        }
        if let (Some(facet_query), Some(stmt)) = (facets, facet_stmt.as_mut())
            && !rowid_matches_facets(stmt, item.cand.rowid, facet_query)?
        {
            continue;
        }
        let Some((title, content)) = text
            .query_row([item.cand.rowid], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })
            .optional()?
        else {
            continue;
        };
        let Some(evidence) = query.find(&[&title, &content]) else {
            continue;
        };
        let score = candidate_score(
            total_docs,
            matched_docs,
            item.cand.content_bytes,
            evidence.title_matches,
        );
        let entry = HeapMatch {
            mode: cfg.mode,
            time: item.time,
            result: SearchResult {
                provider: item.cand.provider,
                id: item.cand.id,
                snippet: evidence.snippet,
                rank: -score,
            },
        };
        push_top_k(&mut heap, cfg.limit, entry);
    }
    let mut out = heap.into_vec();
    out.sort();
    Ok(out.into_iter().map(|m| m.result).collect())
}

fn group_keys_by_agent(
    keys: &HashSet<(String, String)>,
) -> HashMap<&str, Vec<&str>> {
    let mut grouped: HashMap<&str, Vec<&str>> = HashMap::new();
    for (provider, id) in keys {
        grouped
            .entry(provider.as_str())
            .or_default()
            .push(id.as_str());
    }
    grouped
}

fn row_matches_json_facets(
    query: &Query,
    files_json: &str,
    models_json: &str,
) -> crate::Result<bool> {
    if let Some(needles) = &query.files {
        let paths: Vec<String> = serde_json::from_str(files_json)?;
        if !crate::query::matches_any_substring(&paths, needles) {
            return Ok(false);
        }
    }
    if let Some(needles) = &query.models {
        let models: Vec<String> = serde_json::from_str(models_json)?;
        if !crate::query::matches_any_substring(&models, needles) {
            return Ok(false);
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests;
