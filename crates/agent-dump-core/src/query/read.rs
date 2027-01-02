use crate::output::{i18n::t, render};
use crate::query::{context, text, transcript};
use crate::session::{Message, Part, SessionData, timestamp::Timestamp};
use jiff::civil::Date;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::fmt::Write;

const CACHE_MIN_BYTES: usize = 4096;
pub const CHECKPOINT_MIN_BYTES: usize = 32_768;
pub const CHECKPOINT_STRIDE: usize = 4_096;
const DETAILS_CACHE_MAX_BYTES: usize = 64 * 1024 * 1024;
const DETAILS_CACHE_SINGLE_MAX_BYTES: usize = 128 * 1024 * 1024;

#[derive(Clone, Copy, Default, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Order {
    Asc,
    #[default]
    Desc,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Options {
    pub limit: u32,
    pub max_chars: u32,
    pub order: Order,
    pub role: Option<String>,
    pub keyword: Option<String>,
    pub details: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<String>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            limit: 20,
            max_chars: 12_000,
            order: Order::Desc,
            role: None,
            keyword: None,
            details: false,
            since: None,
            until: None,
        }
    }
}

fn parse_iso_date(raw: &str) -> Option<Date> {
    if raw.len() != 10 {
        return None;
    }
    let date: Date = raw.parse().ok()?;
    (date.year() > 0).then_some(date)
}

impl Options {
    fn date_bounds(&self) -> Option<(Option<Date>, Option<Date>)> {
        if self.details && (self.since.is_some() || self.until.is_some()) {
            return None;
        }
        let since = match &self.since {
            Some(raw) => Some(parse_iso_date(raw)?),
            None => None,
        };
        let until = match &self.until {
            Some(raw) => Some(parse_iso_date(raw)?),
            None => None,
        };
        if let (Some(since), Some(until)) = (since, until)
            && since > until
        {
            return None;
        }
        Some((since, until))
    }

    fn valid(&self) -> bool {
        (1..=100).contains(&self.limit)
            && (1..=100_000).contains(&self.max_chars)
            && self
                .role
                .as_ref()
                .is_none_or(|s| !s.trim().is_empty() && s.len() <= 100)
            && self.keyword.as_ref().is_none_or(|s| {
                !text::normalize(s).is_empty() && s.len() <= 4096
            })
            && self.date_bounds().is_some()
    }
}

pub enum Request {
    Start(Options),
    Continue(String),
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Cursor {
    uri: String,
    revision: String,
    options: Options,
    position: usize,
    offset: usize,
}

impl Cursor {
    fn decode(raw: &str) -> Option<Self> {
        let raw = raw.strip_prefix("r1.")?;
        // Allow escaped URI/filter text while bounding untrusted allocations.
        if raw.len() > 131_072 || raw.len() % 2 != 0 {
            return None;
        }
        let bytes: Option<Vec<_>> = raw
            .as_bytes()
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| {
                u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()
            })
            .collect();
        serde_json::from_slice(&bytes?).ok()
    }

    fn encode(&self) -> crate::Result<String> {
        let mut value = String::from("r1.");
        for byte in serde_json::to_vec(self)? {
            write!(value, "{byte:02x}")?;
        }
        Ok(value)
    }

    const fn advance(&mut self) {
        self.position = match self.options.order {
            Order::Asc => self.position + 1,
            Order::Desc => self.position - 1,
        };
        self.offset = 0;
    }
}

#[derive(Serialize)]
pub struct TextSpan {
    pub start: usize,
    pub end: usize,
    pub date: Option<String>,
}

#[derive(Serialize)]
pub struct Fragment {
    pub position: usize,
    pub locator: String,
    pub role: String,
    pub text: String,
    pub start: usize,
    pub end: usize,
    pub total_chars: usize,
    pub truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text_spans: Option<Vec<TextSpan>>,
}

#[derive(Serialize)]
pub struct Page {
    pub uri: String,
    pub revision: String,
    pub total_messages: usize,
    pub options: Options,
    pub messages: Vec<Fragment>,
    pub next_cursor: Option<String>,
}

#[derive(Clone)]
struct SegmentInfo {
    safe_chars: usize,
    all_safe_ascii: bool,
    has_unsafe: bool,
    // Byte offset of safe char `(idx + 1) * CHECKPOINT_STRIDE`.
    checkpoints: Vec<usize>,
}

struct CachedDetailsBody {
    body: String,
    info: SegmentInfo,
    bytes: usize,
}

/// Reusable per-session index of segment lengths and UTF-8 checkpoints so
/// multi-page reads of giant messages avoid re-scanning the entire message.
#[derive(Default)]
pub struct ReadCache {
    visible: HashMap<usize, Vec<SegmentInfo>>,
    details_plain: HashMap<usize, Vec<SegmentInfo>>,
    details_rendered: HashMap<usize, CachedDetailsBody>,
    details_rendered_order: VecDeque<usize>,
    details_rendered_bytes: usize,
    // Per-message cleanliness state for unfiltered visible segments:
    // 0 = unknown, 1 = clean (no unsafe bytes), 2 = contains unsafe bytes.
    visible_clean: Vec<u8>,
}

impl ReadCache {
    fn visible_clean_state(&self, msg_idx: usize) -> u8 {
        self.visible_clean.get(msg_idx).copied().unwrap_or(0)
    }

    fn set_visible_clean_state(
        &mut self,
        total_messages: usize,
        msg_idx: usize,
        clean: bool,
    ) {
        if self.visible_clean.len() < total_messages {
            self.visible_clean.resize(total_messages, 0);
        }
        if let Some(slot) = self.visible_clean.get_mut(msg_idx) {
            *slot = if clean { 1 } else { 2 };
        }
    }

    fn get_details_rendered(
        &mut self,
        msg_idx: usize,
    ) -> Option<&CachedDetailsBody> {
        if !self.details_rendered.contains_key(&msg_idx) {
            return None;
        }
        if self.details_rendered_order.back() != Some(&msg_idx)
            && let Some(pos) = self
                .details_rendered_order
                .iter()
                .position(|&idx| idx == msg_idx)
        {
            self.details_rendered_order.remove(pos);
            self.details_rendered_order.push_back(msg_idx);
        }
        self.details_rendered.get(&msg_idx)
    }

    fn insert_details_rendered(
        &mut self,
        msg_idx: usize,
        body: String,
        info: SegmentInfo,
    ) -> Result<&CachedDetailsBody, (String, SegmentInfo)> {
        let bytes = body.len().saturating_add(
            info.checkpoints.len() * std::mem::size_of::<usize>(),
        );
        if bytes > DETAILS_CACHE_SINGLE_MAX_BYTES {
            return Err((body, info));
        }
        if let Some(old) = self.details_rendered.remove(&msg_idx) {
            self.details_rendered_bytes =
                self.details_rendered_bytes.saturating_sub(old.bytes);
            if let Some(pos) = self
                .details_rendered_order
                .iter()
                .position(|&idx| idx == msg_idx)
            {
                self.details_rendered_order.remove(pos);
            }
        }
        if bytes > DETAILS_CACHE_MAX_BYTES {
            // Retain at most one oversized rendered tool message so sequential
            // pagination does not thrash while keeping memory bounded.
            self.details_rendered.clear();
            self.details_rendered_order.clear();
            self.details_rendered_bytes = 0;
        } else {
            while !self.details_rendered_order.is_empty()
                && self.details_rendered_bytes.saturating_add(bytes)
                    > DETAILS_CACHE_MAX_BYTES
            {
                if let Some(evicted_idx) =
                    self.details_rendered_order.pop_front()
                    && let Some(evicted) =
                        self.details_rendered.remove(&evicted_idx)
                {
                    self.details_rendered_bytes = self
                        .details_rendered_bytes
                        .saturating_sub(evicted.bytes);
                }
            }
        }
        self.details_rendered_bytes =
            self.details_rendered_bytes.saturating_add(bytes);
        self.details_rendered_order.push_back(msg_idx);
        self.details_rendered
            .insert(msg_idx, CachedDetailsBody { body, info, bytes });
        Ok(&self.details_rendered[&msg_idx])
    }
}

pub fn request_is_details(request: &Request) -> Option<bool> {
    match request {
        Request::Start(options) => Some(options.details),
        Request::Continue(raw) => {
            Cursor::decode(raw).map(|cursor| cursor.options.details)
        }
    }
}

pub fn date_utc_bounds(
    since: Option<Date>,
    until: Option<Date>,
) -> (Option<i64>, Option<i64>) {
    let zone = jiff::tz::TimeZone::system();
    let since_lo = since.and_then(|date| {
        (1900..=9000)
            .contains(&date.year())
            .then_some(date)
            .and_then(|date| {
                zone.to_ambiguous_timestamp(date.at(0, 0, 0, 0))
                    .earlier()
                    .ok()
                    .map(jiff::Timestamp::as_microsecond)
            })
    });
    let until_hi_excl = until.and_then(|date| {
        (1900..=9000)
            .contains(&date.year())
            .then_some(date)
            .and_then(|date| {
                let next = date.tomorrow().ok()?;
                zone.to_ambiguous_timestamp(next.at(0, 0, 0, 0))
                    .later()
                    .ok()
                    .map(jiff::Timestamp::as_microsecond)
            })
    });
    (since_lo, until_hi_excl)
}

pub struct SegmentMeta {
    pub safe_chars: usize,
    pub all_safe_ascii: bool,
    pub has_unsafe: bool,
    pub checkpoints: Vec<u32>,
}

pub fn analyze_for_store(text: &str, build_checkpoints: bool) -> SegmentMeta {
    let info = analyze_segment(text, build_checkpoints);
    SegmentMeta {
        safe_chars: info.safe_chars,
        all_safe_ascii: info.all_safe_ascii,
        has_unsafe: info.has_unsafe,
        checkpoints: info
            .checkpoints
            .into_iter()
            .filter_map(|cp| u32::try_from(cp).ok())
            .collect(),
    }
}

pub fn analyze_already_safe_for_store(
    text: &str,
    build_checkpoints: bool,
) -> SegmentMeta {
    let info = analyze_already_safe(text, build_checkpoints);
    SegmentMeta {
        safe_chars: info.safe_chars,
        all_safe_ascii: info.all_safe_ascii,
        has_unsafe: false,
        checkpoints: info
            .checkpoints
            .into_iter()
            .filter_map(|cp| u32::try_from(cp).ok())
            .collect(),
    }
}

pub fn has_unsafe_bytes_fast(text: &str) -> bool {
    has_unsafe_bytes(text)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Prefilter {
    Skip,
    Check,
}

pub struct IndexedSegmentMeta {
    pub time_micros: Option<i64>,
    pub byte_len: u32,
    pub safe_chars: usize,
    pub all_safe_ascii: bool,
    pub has_unsafe: bool,
    pub checkpoints: Vec<u32>,
}

pub enum IndexedMessage<'a> {
    SmallVisible {
        role: &'a str,
        has_unsafe: bool,
        segments: Vec<(&'a str, Option<i64>)>,
    },
    LargeVisible {
        role: String,
        segments: Vec<IndexedSegmentMeta>,
    },
    SmallDetails {
        role: &'a str,
        safe_body: &'a str,
        safe_chars: usize,
        all_safe_ascii: bool,
    },
    LargeDetails {
        role: String,
        byte_len: u32,
        safe_chars: usize,
        all_safe_ascii: bool,
        checkpoints: Vec<u32>,
    },
}

pub enum IndexedStoreError {
    Corrupt,
    Other(crate::Error),
}

pub enum IndexedPageError {
    Corrupt,
    Query(crate::Error),
}

pub trait IndexedReadStore {
    fn prefilter(
        &self,
        msg_idx: usize,
        wanted_role: Option<&str>,
        date_bounds: Option<(Option<i64>, Option<i64>)>,
    ) -> Prefilter;

    fn load_message(
        &mut self,
        msg_idx: usize,
        order: Order,
    ) -> Result<IndexedMessage<'_>, IndexedStoreError>;

    fn read_segment_bytes(
        &mut self,
        msg_idx: usize,
        seg_idx: usize,
        byte_start: u32,
        byte_len: u32,
        out: &mut Vec<u8>,
    ) -> Result<(), IndexedStoreError>;
}

#[inline]
const fn is_safe_ascii_byte(b: u8) -> bool {
    ((b >= 0x20) & (b < 0x7f)) | (b == b'\t') | (b == b'\n')
}

fn all_safe_ascii(bytes: &[u8]) -> bool {
    const HI: u64 = 0x8080_8080_8080_8080;
    const SPACE: u64 = 0x2020_2020_2020_2020;
    const ONE: u64 = 0x0101_0101_0101_0101;
    let mut chunks = bytes.chunks_exact(8);
    for chunk in &mut chunks {
        let word = u64::from_ne_bytes(chunk.try_into().unwrap());
        // Fast check for printable ASCII (0x20..=0x7e) across all 8 bytes.
        let has_non_ascii_or_del = (word | word.wrapping_add(ONE)) & HI;
        let has_ctrl = word.wrapping_sub(SPACE) & !word & HI;
        if (has_non_ascii_or_del | has_ctrl) != 0
            && !chunk.iter().all(|&b| is_safe_ascii_byte(b))
        {
            return false;
        }
    }
    chunks.remainder().iter().all(|&b| is_safe_ascii_byte(b))
}

#[inline]
fn utf8_char_step(bytes: &[u8], i: usize) -> (usize, bool) {
    let b = bytes[i];
    if b < 0x80 {
        return (1, is_safe_ascii_byte(b));
    }
    if b < 0xE0 {
        let unsafe_2 = (b == 0xC2 && (0x80..=0x9F).contains(&bytes[i + 1]))
            || (b == 0xD8 && bytes[i + 1] == 0x9C);
        return (2, !unsafe_2);
    }
    if b < 0xF0 {
        let unsafe_3 = b == 0xE2
            && ((bytes[i + 1] == 0x80
                && (bytes[i + 2] == 0x8E
                    || bytes[i + 2] == 0x8F
                    || (0xAA..=0xAE).contains(&bytes[i + 2])))
                || (bytes[i + 1] == 0x81
                    && (0xA6..=0xA9).contains(&bytes[i + 2])));
        return (3, !unsafe_3);
    }
    (4, true)
}

#[inline]
const fn count_utf8_chars_word(word: u64) -> usize {
    const HI: u64 = 0x8080_8080_8080_8080;
    // UTF-8 continuation bytes match 10xxxxxx (bit 7 = 1, bit 6 = 0).
    let cont = (word & HI) & !(word << 1);
    8 - cont.count_ones() as usize
}

#[inline]
const fn utf8_lead_len(b: u8) -> usize {
    if b < 0x80 {
        1
    } else if b < 0xE0 {
        2
    } else if b < 0xF0 {
        3
    } else {
        4
    }
}

fn has_unsafe_bytes(text: &str) -> bool {
    render::has_unsafe_body_char(text)
}

fn has_any_safe_char(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let (step, safe) = utf8_char_step(bytes, i);
        if safe {
            return true;
        }
        i += step;
    }
    false
}

fn analyze_clean_utf8(bytes: &[u8], build_checkpoints: bool) -> SegmentInfo {
    let want_checkpoints =
        build_checkpoints && bytes.len() >= CHECKPOINT_MIN_BYTES;
    let mut checkpoints = Vec::new();
    let mut safe_chars = 0usize;
    let mut next_cp = CHECKPOINT_STRIDE;
    let mut i = 0usize;
    while i + 8 <= bytes.len() {
        let word = u64::from_le_bytes(bytes[i..i + 8].try_into().unwrap());
        let chunk_chars = count_utf8_chars_word(word);
        if want_checkpoints && safe_chars + chunk_chars > next_cp {
            for j in 0..8 {
                if (bytes[i + j] & 0xC0) != 0x80 {
                    if safe_chars == next_cp {
                        checkpoints.push(i + j);
                        next_cp += CHECKPOINT_STRIDE;
                    }
                    safe_chars += 1;
                }
            }
        } else {
            safe_chars += chunk_chars;
        }
        i += 8;
    }
    while i < bytes.len() {
        if (bytes[i] & 0xC0) != 0x80 {
            if want_checkpoints && safe_chars == next_cp {
                checkpoints.push(i);
                next_cp += CHECKPOINT_STRIDE;
            }
            safe_chars += 1;
        }
        i += 1;
    }
    SegmentInfo {
        safe_chars,
        all_safe_ascii: false,
        has_unsafe: false,
        checkpoints,
    }
}

fn analyze_unsafe_utf8(bytes: &[u8], build_checkpoints: bool) -> SegmentInfo {
    let want_checkpoints =
        build_checkpoints && bytes.len() >= CHECKPOINT_MIN_BYTES;
    let mut checkpoints = Vec::new();
    let mut safe_chars = 0usize;
    let mut has_unsafe = false;
    let mut next_cp = CHECKPOINT_STRIDE;
    let mut i = 0;
    while i < bytes.len() {
        let (step, safe) = utf8_char_step(bytes, i);
        if safe {
            if want_checkpoints && safe_chars == next_cp {
                checkpoints.push(i);
                next_cp += CHECKPOINT_STRIDE;
            }
            safe_chars += 1;
        } else {
            has_unsafe = true;
        }
        i += step;
    }
    SegmentInfo {
        safe_chars,
        all_safe_ascii: false,
        has_unsafe,
        checkpoints,
    }
}

fn analyze_segment(text: &str, build_checkpoints: bool) -> SegmentInfo {
    let bytes = text.as_bytes();
    if all_safe_ascii(bytes) {
        return SegmentInfo {
            safe_chars: bytes.len(),
            all_safe_ascii: true,
            has_unsafe: false,
            checkpoints: Vec::new(),
        };
    }
    let want_checkpoints =
        build_checkpoints && bytes.len() >= CHECKPOINT_MIN_BYTES;
    let mut checkpoints = Vec::new();
    let mut safe_chars = 0usize;
    let mut next_cp = CHECKPOINT_STRIDE;
    let mut i = 0usize;
    while i + 8 <= bytes.len() {
        let word = u64::from_le_bytes(bytes[i..i + 8].try_into().unwrap());
        if render::chunk_has_unsafe(bytes, i, word) {
            return analyze_unsafe_utf8(bytes, build_checkpoints);
        }
        let chunk_chars = count_utf8_chars_word(word);
        if want_checkpoints && safe_chars + chunk_chars > next_cp {
            for j in 0..8 {
                if (bytes[i + j] & 0xC0) != 0x80 {
                    if safe_chars == next_cp {
                        checkpoints.push(i + j);
                        next_cp += CHECKPOINT_STRIDE;
                    }
                    safe_chars += 1;
                }
            }
        } else {
            safe_chars += chunk_chars;
        }
        i += 8;
    }
    while i < bytes.len() && (bytes[i] & 0xC0) == 0x80 {
        i += 1;
    }
    while i < bytes.len() {
        let (step, safe) = utf8_char_step(bytes, i);
        if !safe {
            return analyze_unsafe_utf8(bytes, build_checkpoints);
        }
        if want_checkpoints && safe_chars == next_cp {
            checkpoints.push(i);
            next_cp += CHECKPOINT_STRIDE;
        }
        safe_chars += 1;
        i += step;
    }
    SegmentInfo {
        safe_chars,
        all_safe_ascii: false,
        has_unsafe: false,
        checkpoints,
    }
}

fn analyze_already_safe(text: &str, build_checkpoints: bool) -> SegmentInfo {
    let bytes = text.as_bytes();
    if text.is_ascii() {
        return SegmentInfo {
            safe_chars: bytes.len(),
            all_safe_ascii: true,
            has_unsafe: false,
            checkpoints: Vec::new(),
        };
    }
    analyze_clean_utf8(bytes, build_checkpoints)
}

fn skip_clean_utf8_chars(bytes: &[u8], skip: usize) -> Option<usize> {
    if skip == 0 {
        return Some(0);
    }
    let mut seen_leads = 0usize;
    let mut i = 0usize;
    // Stop strictly before `seen_leads + chunk == skip` so we never land mid-char
    // past the target character's lead byte.
    while i + 8 <= bytes.len() {
        let word = u64::from_le_bytes(bytes[i..i + 8].try_into().unwrap());
        let chunk_chars = count_utf8_chars_word(word);
        if seen_leads + chunk_chars < skip {
            seen_leads += chunk_chars;
            i += 8;
        } else {
            break;
        }
    }
    while i < bytes.len() && (bytes[i] & 0xC0) == 0x80 {
        i += 1;
    }
    while seen_leads < skip {
        if i >= bytes.len() {
            return None;
        }
        i += utf8_lead_len(bytes[i]);
        seen_leads += 1;
    }
    Some(i)
}

fn push_safe_slice_from(
    out: &mut String,
    text: &str,
    has_unsafe: bool,
    rel_start: usize,
    rel_end: usize,
) -> bool {
    if rel_start >= rel_end {
        return true;
    }
    if !has_unsafe {
        if text.is_ascii() {
            if rel_end > text.len() {
                return false;
            }
            out.push_str(&text[rel_start..rel_end]);
            return true;
        }
        let bytes = text.as_bytes();
        let Some(start_byte) = skip_clean_utf8_chars(bytes, rel_start) else {
            return false;
        };
        let Some(rel_end_byte) =
            skip_clean_utf8_chars(&bytes[start_byte..], rel_end - rel_start)
        else {
            return false;
        };
        out.push_str(&text[start_byte..start_byte + rel_end_byte]);
        return true;
    }
    let bytes = text.as_bytes();
    let mut cur_char = 0usize;
    let mut i = 0usize;
    while cur_char < rel_start && i < bytes.len() {
        let (step, safe) = utf8_char_step(bytes, i);
        if safe {
            cur_char += 1;
        }
        i += step;
    }
    if cur_char < rel_start {
        return false;
    }
    let mut run_start = None;
    while cur_char < rel_end && i < bytes.len() {
        let (step, safe) = utf8_char_step(bytes, i);
        if safe {
            run_start.get_or_insert(i);
            cur_char += 1;
        } else if let Some(start) = run_start.take() {
            out.push_str(&text[start..i]);
        }
        i += step;
    }
    if let Some(start) = run_start {
        out.push_str(&text[start..i]);
    }
    cur_char == rel_end
}

#[inline]
fn checkpoint_floor(
    checkpoints: &[usize],
    target_char: usize,
) -> (usize, usize) {
    let k = target_char / CHECKPOINT_STRIDE;
    if k == 0 || checkpoints.is_empty() {
        (0, 0)
    } else {
        let idx = (k - 1).min(checkpoints.len() - 1);
        ((idx + 1) * CHECKPOINT_STRIDE, checkpoints[idx])
    }
}

#[inline]
fn checkpoint_floor_u32(
    checkpoints: &[u32],
    target_char: usize,
) -> (usize, usize) {
    let k = target_char / CHECKPOINT_STRIDE;
    if k == 0 || checkpoints.is_empty() {
        (0, 0)
    } else {
        let idx = (k - 1).min(checkpoints.len() - 1);
        ((idx + 1) * CHECKPOINT_STRIDE, checkpoints[idx] as usize)
    }
}

#[inline]
fn checkpoint_ceil_u32(
    checkpoints: &[u32],
    end_char: usize,
    byte_len: usize,
) -> usize {
    if end_char == 0 {
        return 0;
    }
    let k_hi = end_char.div_ceil(CHECKPOINT_STRIDE);
    checkpoints
        .get(k_hi - 1)
        .copied()
        .map_or(byte_len, |cp| cp as usize)
}

fn push_safe_slice(
    out: &mut String,
    text: &str,
    info: &SegmentInfo,
    start_char: usize,
    end_char: usize,
) {
    if start_char >= end_char {
        return;
    }
    if info.all_safe_ascii {
        out.push_str(&text[start_char..end_char]);
        return;
    }
    let (base_char, base_byte) =
        checkpoint_floor(&info.checkpoints, start_char);
    let _ = push_safe_slice_from(
        out,
        &text[base_byte..],
        info.has_unsafe,
        start_char - base_char,
        end_char - base_char,
    );
}

fn slice_already_safe_with_info(
    body: &str,
    info: &SegmentInfo,
    start_char: usize,
    take: usize,
) -> String {
    let end_char = start_char.saturating_add(take).min(info.safe_chars);
    if start_char >= end_char {
        return String::new();
    }
    let mut out = String::with_capacity(end_char - start_char);
    push_safe_slice(&mut out, body, info, start_char, end_char);
    out
}

fn timestamp_from_millis(
    inferred_time: bool,
    millis: i64,
) -> Option<Timestamp> {
    if inferred_time || millis == 0 {
        return None;
    }
    millis
        .checked_mul(1000)
        .and_then(|micros| Timestamp::from_microsecond(micros).ok())
}

fn date_matches(
    date: Option<Date>,
    since_date: Option<Date>,
    until_date: Option<Date>,
) -> bool {
    date.is_some_and(|date| {
        since_date.is_none_or(|since| date >= since)
            && until_date.is_none_or(|until| date <= until)
    })
}

fn plain_details_segments(message: &Message) -> Option<Vec<&str>> {
    if message.extra.contains_key("content")
        || message.parts.iter().any(|p| matches!(p, Part::Tool(_)))
    {
        return None;
    }
    Some(
        message
            .parts
            .iter()
            .filter_map(Part::content)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect(),
    )
}

fn segments_match_query(
    matcher: &text::TextQuery,
    raw_segments: &[&str],
    cached_infos: Option<&[SegmentInfo]>,
    scratch_clean: &mut String,
) -> bool {
    let any_unsafe = match cached_infos {
        Some(infos) => infos.iter().any(|info| info.has_unsafe),
        None => raw_segments.iter().any(|seg| has_unsafe_bytes(seg)),
    };
    if !any_unsafe {
        return matcher.matches_segments(raw_segments);
    }
    scratch_clean.clear();
    let mut ranges = Vec::with_capacity(raw_segments.len());
    for &seg in raw_segments {
        let start = scratch_clean.len();
        render::push_safe_body(scratch_clean, seg);
        ranges.push(start..scratch_clean.len());
    }
    let clean_refs: Vec<&str> = ranges
        .into_iter()
        .map(|range| &scratch_clean[range])
        .collect();
    matcher.matches_segments(&clean_refs)
}

fn init_cursor(
    uri: &str,
    total_messages: usize,
    revision: &str,
    request: &Request,
    zh: bool,
) -> crate::Result<Cursor> {
    let cursor = match request {
        Request::Start(options) => Cursor {
            uri: uri.into(),
            revision: revision.to_owned(),
            position: match options.order {
                Order::Asc => 1,
                Order::Desc => total_messages,
            },
            offset: 0,
            options: options.clone(),
        },
        Request::Continue(raw) => {
            let cursor = Cursor::decode(raw)
                .ok_or_else(|| t("READ_CURSOR_INVALID", zh, &[]))?;
            if cursor.uri != uri || cursor.revision != revision {
                return Err(t("READ_CURSOR_STALE", zh, &[]).into());
            }
            if !(1..=total_messages).contains(&cursor.position) {
                return Err(t("READ_CURSOR_INVALID", zh, &[]).into());
            }
            cursor
        }
    };
    if uri.len() > 4096 || !cursor.options.valid() {
        return Err(t("READ_OPTIONS_INVALID", zh, &[]).into());
    }
    Ok(cursor)
}

fn extract_from_segments(
    segments: &[(&str, Option<Timestamp>, &SegmentInfo)],
    offset: usize,
    remaining: usize,
    include_spans: bool,
) -> (usize, String, Option<Vec<TextSpan>>) {
    let mut total_chars = 0usize;
    for (idx, (_, _, info)) in segments.iter().enumerate() {
        if idx > 0 {
            total_chars += 2;
        }
        total_chars += info.safe_chars;
    }
    let win_end = offset.saturating_add(remaining).min(total_chars);
    let mut out = String::with_capacity(win_end.saturating_sub(offset));
    let mut spans = include_spans.then(Vec::new);
    let mut pos = 0usize;
    for (idx, &(raw, time, info)) in segments.iter().enumerate() {
        if idx > 0 {
            let sep_start = pos;
            let sep_end = pos + 2;
            let o0 = sep_start.max(offset);
            let o1 = sep_end.min(win_end);
            if o0 < o1 {
                out.push_str(&"\n\n"[..o1 - o0]);
            }
            pos = sep_end;
        }
        let seg_start = pos;
        let seg_end = pos + info.safe_chars;
        let o0 = seg_start.max(offset);
        let o1 = seg_end.min(win_end);
        if o0 < o1 {
            push_safe_slice(
                &mut out,
                raw,
                info,
                o0 - seg_start,
                o1 - seg_start,
            );
            if let Some(spans) = spans.as_mut() {
                spans.push(TextSpan {
                    start: o0,
                    end: o1,
                    date: time.map(|t| t.local_date().to_string()),
                });
            }
        }
        pos = seg_end;
        if pos >= win_end {
            break;
        }
    }
    (total_chars, out, spans)
}

fn total_chars_of_infos(infos: &[&SegmentInfo]) -> usize {
    let mut total = 0usize;
    for (idx, info) in infos.iter().enumerate() {
        if idx > 0 {
            total += 2;
        }
        total += info.safe_chars;
    }
    total
}

fn segments_non_empty(segments: &[&str]) -> bool {
    match segments {
        [] => false,
        [only] => has_any_safe_char(only),
        // Two or more segments always produce at least the "\n\n" separator.
        _ => true,
    }
}

pub fn page(
    uri: &str,
    data: &SessionData,
    request: &Request,
    zh: bool,
) -> crate::Result<Page> {
    let revision = context::revision(data)?;
    page_with_revision(uri, data, &revision, request, zh)
}

pub fn page_with_revision(
    uri: &str,
    data: &SessionData,
    revision: &str,
    request: &Request,
    zh: bool,
) -> crate::Result<Page> {
    page_inner(uri, data, revision, request, None, zh)
}

pub fn page_with_cache(
    uri: &str,
    data: &SessionData,
    revision: &str,
    request: &Request,
    cache: &mut ReadCache,
    zh: bool,
) -> crate::Result<Page> {
    page_inner(uri, data, revision, request, Some(cache), zh)
}

enum StepOutcome {
    Skip,
    StopHere,
    Emitted(Fragment),
}

struct PageStepCtx<'a> {
    revision: &'a str,
    total_messages: usize,
    position: usize,
    offset: usize,
    remaining: usize,
    lookahead: bool,
    since_date: Option<Date>,
    until_date: Option<Date>,
    matcher: Option<&'a text::TextQuery>,
    zh: bool,
}

#[allow(clippy::too_many_arguments)]
fn eval_segment_slice(
    role: &str,
    all_segments: &[(&str, Option<Timestamp>)],
    include_spans: bool,
    step: &PageStepCtx<'_>,
    cache_slot: Option<&mut HashMap<usize, Vec<SegmentInfo>>>,
    msg_idx: usize,
    pre_matched: bool,
    known_clean: Option<bool>,
    scratch_clean: &mut String,
) -> crate::Result<StepOutcome> {
    let date_filtered = step.since_date.is_some() || step.until_date.is_some();
    let kept_indices: Vec<usize> = if pre_matched {
        (0..all_segments.len()).collect()
    } else {
        let mut kept = Vec::with_capacity(all_segments.len());
        let mut raw_refs = Vec::with_capacity(all_segments.len());
        for (seg_idx, &(seg_text, time)) in all_segments.iter().enumerate() {
            if date_filtered
                && !date_matches(
                    time.map(Timestamp::local_date),
                    step.since_date,
                    step.until_date,
                )
            {
                continue;
            }
            kept.push(seg_idx);
            raw_refs.push(seg_text);
        }
        let non_empty = segments_non_empty(&raw_refs);
        let matched = non_empty
            && step.matcher.is_none_or(|m| {
                let cached = (!date_filtered)
                    .then(|| {
                        cache_slot
                            .as_deref()
                            .and_then(|c| c.get(&msg_idx))
                            .map(Vec::as_slice)
                    })
                    .flatten();
                segments_match_query(m, &raw_refs, cached, scratch_clean)
            });
        if !matched {
            if step.offset != 0 {
                return Err(t("READ_CURSOR_INVALID", step.zh, &[]).into());
            }
            return Ok(StepOutcome::Skip);
        }
        kept
    };
    if step.lookahead && step.offset == 0 {
        return Ok(StepOutcome::StopHere);
    }

    let analyze_one = |s: &str, want_cp: bool| {
        if known_clean == Some(true) {
            analyze_already_safe(s, want_cp)
        } else {
            analyze_segment(s, want_cp)
        }
    };
    let raw_bytes: usize = all_segments.iter().map(|(s, _)| s.len()).sum();
    let owned_infos;
    let all_infos: Option<&[SegmentInfo]> = if let Some(map) = cache_slot
        && raw_bytes >= CACHE_MIN_BYTES
    {
        Some(map.entry(msg_idx).or_insert_with(|| {
            all_segments
                .iter()
                .map(|(s, _)| analyze_one(s, true))
                .collect()
        }))
    } else {
        None
    };
    let kept_with_info: Vec<(&str, Option<Timestamp>, &SegmentInfo)> =
        if let Some(infos) = all_infos {
            kept_indices
                .iter()
                .map(|&idx| {
                    let (text, time) = all_segments[idx];
                    (text, time, &infos[idx])
                })
                .collect()
        } else {
            owned_infos = kept_indices
                .iter()
                .map(|&idx| analyze_one(all_segments[idx].0, false))
                .collect::<Vec<_>>();
            kept_indices
                .iter()
                .zip(owned_infos.iter())
                .map(|(&idx, info)| {
                    let (text, time) = all_segments[idx];
                    (text, time, info)
                })
                .collect()
        };

    let info_refs: Vec<&SegmentInfo> =
        kept_with_info.iter().map(|(_, _, info)| *info).collect();
    let total_chars = total_chars_of_infos(&info_refs);
    if step.offset >= total_chars {
        return Err(t("READ_CURSOR_INVALID", step.zh, &[]).into());
    }
    if step.lookahead {
        return Ok(StepOutcome::StopHere);
    }
    let (total_chars, text, spans) = extract_from_segments(
        &kept_with_info,
        step.offset,
        step.remaining,
        include_spans,
    );
    let length = step
        .offset
        .saturating_add(step.remaining)
        .min(total_chars)
        .saturating_sub(step.offset);
    let end = step.offset + length;
    Ok(StepOutcome::Emitted(Fragment {
        position: step.position,
        locator: format!("{}:{}", step.revision, step.position),
        role: role.to_owned(),
        text,
        start: step.offset,
        end,
        total_chars,
        truncated: step.offset != 0 || end < total_chars,
        text_spans: spans,
    }))
}

fn eval_rendered_details(
    role: &str,
    body: &str,
    info: &SegmentInfo,
    step: &PageStepCtx<'_>,
) -> crate::Result<StepOutcome> {
    if body.is_empty() || step.matcher.is_some_and(|m| !m.matches_str(body)) {
        if step.offset != 0 {
            return Err(t("READ_CURSOR_INVALID", step.zh, &[]).into());
        }
        return Ok(StepOutcome::Skip);
    }
    let total_chars = info.safe_chars;
    if step.offset >= total_chars {
        return Err(t("READ_CURSOR_INVALID", step.zh, &[]).into());
    }
    if step.lookahead {
        return Ok(StepOutcome::StopHere);
    }
    let text =
        slice_already_safe_with_info(body, info, step.offset, step.remaining);
    let end = step.offset.saturating_add(step.remaining).min(total_chars);
    Ok(StepOutcome::Emitted(Fragment {
        position: step.position,
        locator: format!("{}:{}", step.revision, step.position),
        role: role.to_owned(),
        text,
        start: step.offset,
        end,
        total_chars,
        truncated: step.offset != 0 || end < total_chars,
        text_spans: None,
    }))
}

fn eval_details_message(
    message: &Message,
    msg_idx: usize,
    step: &PageStepCtx<'_>,
    cache: Option<&mut ReadCache>,
    scratch_clean: &mut String,
) -> crate::Result<StepOutcome> {
    if let Some(plain_segs) = plain_details_segments(message) {
        let segs: Vec<(&str, Option<Timestamp>)> =
            plain_segs.into_iter().map(|s| (s, None)).collect();
        return eval_segment_slice(
            &message.role,
            &segs,
            false,
            step,
            cache.map(|c| &mut c.details_plain),
            msg_idx,
            false,
            None,
            scratch_clean,
        );
    }
    if let Some(cache) = cache {
        if let Some(cached) = cache.get_details_rendered(msg_idx) {
            return eval_rendered_details(
                &message.role,
                &cached.body,
                &cached.info,
                step,
            );
        }
        let body = render::reader_message(message, true);
        let info = analyze_already_safe(&body, true);
        return match cache.insert_details_rendered(msg_idx, body, info) {
            Ok(cached) => eval_rendered_details(
                &message.role,
                &cached.body,
                &cached.info,
                step,
            ),
            Err((body, info)) => {
                eval_rendered_details(&message.role, &body, &info, step)
            }
        };
    }
    let body = render::reader_message(message, true);
    let info = analyze_already_safe(&body, false);
    eval_rendered_details(&message.role, &body, &info, step)
}

fn eval_visible_message<'a>(
    message: &'a Message,
    msg_idx: usize,
    step: &PageStepCtx<'_>,
    mut cache: Option<&mut ReadCache>,
    borrowed_segs: &mut Vec<(&'a str, Option<Timestamp>)>,
    scratch_clean: &mut String,
) -> crate::Result<StepOutcome> {
    if message.extra.contains_key("content") {
        let legacy = transcript::visible_segments(message);
        let refs: Vec<(&str, Option<Timestamp>)> = legacy
            .iter()
            .map(|(text, time)| (text.as_ref(), *time))
            .collect();
        return eval_segment_slice(
            &message.role,
            &refs,
            true,
            step,
            cache.map(|c| &mut c.visible),
            msg_idx,
            false,
            None,
            scratch_clean,
        );
    }
    borrowed_segs.clear();
    for part in &message.parts {
        if let Part::Text(part) = part {
            let text = part.text.trim();
            if !text.is_empty() {
                borrowed_segs.push((
                    text,
                    timestamp_from_millis(
                        message.inferred_time,
                        part.time_created,
                    ),
                ));
            }
        }
    }
    if step.since_date.is_none()
        && step.until_date.is_none()
        && let Some(matcher) = step.matcher
    {
        if borrowed_segs.is_empty() {
            if step.offset != 0 {
                return Err(t("READ_CURSOR_INVALID", step.zh, &[]).into());
            }
            return Ok(StepOutcome::Skip);
        }
        let clean_state = cache
            .as_deref()
            .map_or(0, |c| c.visible_clean_state(msg_idx));
        let is_clean = match clean_state {
            1 => true,
            2 => false,
            _ => {
                let clean =
                    borrowed_segs.iter().all(|(seg, _)| !has_unsafe_bytes(seg));
                if let Some(c) = cache.as_deref_mut() {
                    c.set_visible_clean_state(
                        step.total_messages,
                        msg_idx,
                        clean,
                    );
                }
                clean
            }
        };
        let matched = if is_clean {
            if let [(only, _)] = borrowed_segs.as_slice() {
                matcher.matches_str(only)
            } else {
                let refs: Vec<&str> =
                    borrowed_segs.iter().map(|(s, _)| *s).collect();
                matcher.matches_segments(&refs)
            }
        } else {
            let refs: Vec<&str> =
                borrowed_segs.iter().map(|(s, _)| *s).collect();
            segments_match_query(matcher, &refs, None, scratch_clean)
        };
        if !matched {
            if step.offset != 0 {
                return Err(t("READ_CURSOR_INVALID", step.zh, &[]).into());
            }
            return Ok(StepOutcome::Skip);
        }
        return eval_segment_slice(
            &message.role,
            borrowed_segs,
            true,
            step,
            cache.map(|c| &mut c.visible),
            msg_idx,
            true,
            Some(is_clean),
            scratch_clean,
        );
    }
    eval_segment_slice(
        &message.role,
        borrowed_segs,
        true,
        step,
        cache.map(|c| &mut c.visible),
        msg_idx,
        false,
        None,
        scratch_clean,
    )
}

fn page_inner(
    uri: &str,
    data: &SessionData,
    revision: &str,
    request: &Request,
    mut cache: Option<&mut ReadCache>,
    zh: bool,
) -> crate::Result<Page> {
    let total_messages = data.messages.len();
    let mut cursor = init_cursor(uri, total_messages, revision, request, zh)?;
    let (since_date, until_date) = cursor
        .options
        .date_bounds()
        .ok_or_else(|| t("READ_OPTIONS_INVALID", zh, &[]))?;
    let matcher = cursor
        .options
        .keyword
        .as_ref()
        .map(|s| text::TextQuery::new(s, text::Mode::Phrase));
    let mut remaining = cursor.options.max_chars as usize;
    let mut messages = Vec::new();
    let mut next_cursor = None;
    let mut scratch_clean = String::new();
    let mut borrowed_segs: Vec<(&str, Option<Timestamp>)> = Vec::new();

    while (1..=total_messages).contains(&cursor.position) {
        let msg_idx = cursor.position - 1;
        let message = &data.messages[msg_idx];
        if cursor
            .options
            .role
            .as_ref()
            .is_some_and(|role| role != &message.role)
        {
            if cursor.offset != 0 {
                return Err(t("READ_CURSOR_INVALID", zh, &[]).into());
            }
            cursor.advance();
            continue;
        }
        let step = PageStepCtx {
            revision,
            total_messages,
            position: cursor.position,
            offset: cursor.offset,
            remaining,
            lookahead: remaining == 0
                || messages.len() >= cursor.options.limit as usize,
            since_date,
            until_date,
            matcher: matcher.as_ref(),
            zh,
        };
        let outcome = if cursor.options.details {
            eval_details_message(
                message,
                msg_idx,
                &step,
                cache.as_deref_mut(),
                &mut scratch_clean,
            )?
        } else {
            eval_visible_message(
                message,
                msg_idx,
                &step,
                cache.as_deref_mut(),
                &mut borrowed_segs,
                &mut scratch_clean,
            )?
        };
        match outcome {
            StepOutcome::Skip => cursor.advance(),
            StepOutcome::StopHere => {
                next_cursor = Some(cursor.encode()?);
                break;
            }
            StepOutcome::Emitted(fragment) => {
                let end = fragment.end;
                let total_chars = fragment.total_chars;
                let length = end - fragment.start;
                messages.push(fragment);
                remaining -= length;
                if end < total_chars {
                    cursor.offset = end;
                    next_cursor = Some(cursor.encode()?);
                    break;
                }
                cursor.advance();
            }
        }
    }

    Ok(Page {
        uri: cursor.uri,
        revision: revision.to_owned(),
        total_messages,
        options: cursor.options,
        messages,
        next_cursor,
    })
}

enum LargeLoaded {
    Visible {
        role: String,
        segments: Vec<IndexedSegmentMeta>,
    },
    Details {
        role: String,
        byte_len: u32,
        safe_chars: usize,
        all_safe_ascii: bool,
        checkpoints: Vec<u32>,
    },
}

fn map_store_error(error: IndexedStoreError) -> IndexedPageError {
    match error {
        IndexedStoreError::Corrupt => IndexedPageError::Corrupt,
        IndexedStoreError::Other(err) => IndexedPageError::Query(err),
    }
}

fn extract_partial_segment(
    store: &mut impl IndexedReadStore,
    msg_idx: usize,
    seg_idx: usize,
    meta: &IndexedSegmentMeta,
    char_range: std::ops::Range<usize>,
    slice_buf: &mut Vec<u8>,
    out: &mut String,
) -> Result<(), IndexedPageError> {
    let byte_len = meta.byte_len as usize;
    let (lo_char, lo_byte, hi_byte) = if meta.all_safe_ascii {
        if char_range.end > byte_len {
            return Err(IndexedPageError::Corrupt);
        }
        (char_range.start, char_range.start, char_range.end)
    } else {
        let (lo_char, lo_byte) =
            checkpoint_floor_u32(&meta.checkpoints, char_range.start);
        let hi_byte =
            checkpoint_ceil_u32(&meta.checkpoints, char_range.end, byte_len);
        if lo_byte > hi_byte || hi_byte > byte_len {
            return Err(IndexedPageError::Corrupt);
        }
        (lo_char, lo_byte, hi_byte)
    };
    let read_start =
        u32::try_from(lo_byte).map_err(|_| IndexedPageError::Corrupt)?;
    let read_len = u32::try_from(hi_byte - lo_byte)
        .map_err(|_| IndexedPageError::Corrupt)?;
    store
        .read_segment_bytes(msg_idx, seg_idx, read_start, read_len, slice_buf)
        .map_err(map_store_error)?;
    let slice_str = std::str::from_utf8(slice_buf)
        .map_err(|_| IndexedPageError::Corrupt)?;
    if meta.all_safe_ascii {
        if !all_safe_ascii(slice_str.as_bytes()) {
            return Err(IndexedPageError::Corrupt);
        }
        out.push_str(slice_str);
    } else if !push_safe_slice_from(
        out,
        slice_str,
        meta.has_unsafe,
        char_range.start - lo_char,
        char_range.end - lo_char,
    ) {
        return Err(IndexedPageError::Corrupt);
    }
    Ok(())
}

struct IndexedStepCtx<'a> {
    revision: &'a str,
    position: usize,
    offset: usize,
    remaining: usize,
    lookahead: bool,
    wanted_role: Option<&'a str>,
    since_date: Option<Date>,
    until_date: Option<Date>,
    include_spans: bool,
    matcher: Option<&'a text::TextQuery>,
    zh: bool,
}

fn invalid_cursor_err(zh: bool) -> IndexedPageError {
    IndexedPageError::Query(t("READ_CURSOR_INVALID", zh, &[]).into())
}

fn skip_or_invalid(
    step: &IndexedStepCtx<'_>,
) -> Result<StepOutcome, IndexedPageError> {
    if step.offset != 0 {
        return Err(invalid_cursor_err(step.zh));
    }
    Ok(StepOutcome::Skip)
}

fn eval_indexed_small_details(
    role: &str,
    safe_body: &str,
    safe_chars: usize,
    all_safe_ascii_flag: bool,
    step: &IndexedStepCtx<'_>,
) -> Result<StepOutcome, IndexedPageError> {
    if step.wanted_role.is_some_and(|wanted| wanted != role)
        || safe_chars == 0
        || safe_body.is_empty()
        || step.matcher.is_some_and(|m| !m.matches_str(safe_body))
    {
        return skip_or_invalid(step);
    }
    if step.lookahead && step.offset == 0 {
        return Ok(StepOutcome::StopHere);
    }
    if step.offset >= safe_chars {
        return Err(invalid_cursor_err(step.zh));
    }
    if step.lookahead {
        return Ok(StepOutcome::StopHere);
    }
    let win_end = step.offset.saturating_add(step.remaining).min(safe_chars);
    let mut text = String::with_capacity(win_end - step.offset);
    if all_safe_ascii_flag {
        if win_end > safe_body.len()
            || !all_safe_ascii(&safe_body.as_bytes()[step.offset..win_end])
        {
            return Err(IndexedPageError::Corrupt);
        }
        text.push_str(&safe_body[step.offset..win_end]);
    } else if !push_safe_slice_from(
        &mut text,
        safe_body,
        false,
        step.offset,
        win_end,
    ) {
        return Err(IndexedPageError::Corrupt);
    }
    Ok(StepOutcome::Emitted(Fragment {
        position: step.position,
        locator: format!("{}:{}", step.revision, step.position),
        role: role.to_owned(),
        text,
        start: step.offset,
        end: win_end,
        total_chars: safe_chars,
        truncated: step.offset != 0 || win_end < safe_chars,
        text_spans: None,
    }))
}

fn eval_indexed_small_visible(
    role: &str,
    has_unsafe: bool,
    segments: &[(&str, Option<i64>)],
    step: &IndexedStepCtx<'_>,
    scratch_clean: &mut String,
) -> Result<StepOutcome, IndexedPageError> {
    if step.wanted_role.is_some_and(|wanted| wanted != role) {
        return skip_or_invalid(step);
    }
    let date_filtered = step.since_date.is_some() || step.until_date.is_some();
    let mut kept: Vec<(&str, Option<Timestamp>)> =
        Vec::with_capacity(segments.len());
    let mut raw_refs: Vec<&str> = Vec::with_capacity(segments.len());
    for &(seg_text, time_micros) in segments {
        let time =
            time_micros.and_then(|m| Timestamp::from_microsecond(m).ok());
        if date_filtered
            && !date_matches(
                time.map(Timestamp::local_date),
                step.since_date,
                step.until_date,
            )
        {
            continue;
        }
        kept.push((seg_text, time));
        raw_refs.push(seg_text);
    }
    let non_empty = if has_unsafe {
        segments_non_empty(&raw_refs)
    } else {
        match raw_refs.as_slice() {
            [] => false,
            [only] => !only.is_empty(),
            _ => true,
        }
    };
    let matched = non_empty
        && step.matcher.is_none_or(|m| {
            if has_unsafe {
                segments_match_query(m, &raw_refs, None, scratch_clean)
            } else if let [only] = raw_refs.as_slice() {
                m.matches_str(only)
            } else {
                m.matches_segments(&raw_refs)
            }
        });
    if !matched {
        return skip_or_invalid(step);
    }
    if step.lookahead && step.offset == 0 {
        return Ok(StepOutcome::StopHere);
    }
    let infos: Vec<SegmentInfo> = kept
        .iter()
        .map(|(s, _)| {
            if has_unsafe {
                analyze_segment(s, false)
            } else {
                analyze_already_safe(s, false)
            }
        })
        .collect();
    let info_refs: Vec<&SegmentInfo> = infos.iter().collect();
    let total_chars = total_chars_of_infos(&info_refs);
    if step.offset >= total_chars {
        return Err(invalid_cursor_err(step.zh));
    }
    if step.lookahead {
        return Ok(StepOutcome::StopHere);
    }
    let joined: Vec<(&str, Option<Timestamp>, &SegmentInfo)> = kept
        .iter()
        .zip(infos.iter())
        .map(|(&(s, t), info)| (s, t, info))
        .collect();
    let (total_chars, text, spans) = extract_from_segments(
        &joined,
        step.offset,
        step.remaining,
        step.include_spans,
    );
    let win_end = step.offset.saturating_add(step.remaining).min(total_chars);
    Ok(StepOutcome::Emitted(Fragment {
        position: step.position,
        locator: format!("{}:{}", step.revision, step.position),
        role: role.to_owned(),
        text,
        start: step.offset,
        end: win_end,
        total_chars,
        truncated: step.offset != 0 || win_end < total_chars,
        text_spans: spans,
    }))
}

fn eval_indexed_large_details(
    store: &mut impl IndexedReadStore,
    msg_idx: usize,
    role: String,
    meta: &IndexedSegmentMeta,
    step: &IndexedStepCtx<'_>,
    slice_buf: &mut Vec<u8>,
) -> Result<StepOutcome, IndexedPageError> {
    if step.wanted_role.is_some_and(|wanted| wanted != role)
        || meta.safe_chars == 0
    {
        return skip_or_invalid(step);
    }
    let loaded_full = if let Some(m) = step.matcher {
        store
            .read_segment_bytes(msg_idx, 0, 0, meta.byte_len, slice_buf)
            .map_err(map_store_error)?;
        let body = std::str::from_utf8(slice_buf)
            .map_err(|_| IndexedPageError::Corrupt)?;
        if !m.matches_str(body) {
            return skip_or_invalid(step);
        }
        true
    } else {
        false
    };
    if step.lookahead && step.offset == 0 {
        return Ok(StepOutcome::StopHere);
    }
    if step.offset >= meta.safe_chars {
        return Err(invalid_cursor_err(step.zh));
    }
    if step.lookahead {
        return Ok(StepOutcome::StopHere);
    }
    let win_end = step
        .offset
        .saturating_add(step.remaining)
        .min(meta.safe_chars);
    let mut text = String::with_capacity(win_end - step.offset);
    if loaded_full {
        let body = std::str::from_utf8(slice_buf)
            .map_err(|_| IndexedPageError::Corrupt)?;
        if meta.all_safe_ascii {
            if win_end > body.len()
                || !all_safe_ascii(&body.as_bytes()[step.offset..win_end])
            {
                return Err(IndexedPageError::Corrupt);
            }
            text.push_str(&body[step.offset..win_end]);
        } else {
            let (lo_char, lo_byte) =
                checkpoint_floor_u32(&meta.checkpoints, step.offset);
            if lo_byte > body.len()
                || !body.is_char_boundary(lo_byte)
                || !push_safe_slice_from(
                    &mut text,
                    &body[lo_byte..],
                    false,
                    step.offset - lo_char,
                    win_end - lo_char,
                )
            {
                return Err(IndexedPageError::Corrupt);
            }
        }
    } else {
        extract_partial_segment(
            store,
            msg_idx,
            0,
            meta,
            step.offset..win_end,
            slice_buf,
            &mut text,
        )?;
    }
    Ok(StepOutcome::Emitted(Fragment {
        position: step.position,
        locator: format!("{}:{}", step.revision, step.position),
        role,
        text,
        start: step.offset,
        end: win_end,
        total_chars: meta.safe_chars,
        truncated: step.offset != 0 || win_end < meta.safe_chars,
        text_spans: None,
    }))
}

fn eval_indexed_large_visible(
    store: &mut impl IndexedReadStore,
    msg_idx: usize,
    role: String,
    segments: &[IndexedSegmentMeta],
    step: &IndexedStepCtx<'_>,
    scratch_clean: &mut String,
    slice_buf: &mut Vec<u8>,
) -> Result<StepOutcome, IndexedPageError> {
    if step.wanted_role.is_some_and(|wanted| wanted != role) {
        return skip_or_invalid(step);
    }
    let date_filtered = step.since_date.is_some() || step.until_date.is_some();
    let mut kept: Vec<(usize, Option<Timestamp>, &IndexedSegmentMeta)> =
        Vec::with_capacity(segments.len());
    for (seg_idx, meta) in segments.iter().enumerate() {
        let time = meta
            .time_micros
            .and_then(|m| Timestamp::from_microsecond(m).ok());
        if date_filtered
            && !date_matches(
                time.map(Timestamp::local_date),
                step.since_date,
                step.until_date,
            )
        {
            continue;
        }
        kept.push((seg_idx, time, meta));
    }
    let non_empty = match kept.as_slice() {
        [] => false,
        [(_, _, only)] => only.safe_chars > 0,
        _ => true,
    };
    if !non_empty {
        return skip_or_invalid(step);
    }
    let loaded_segments: Option<Vec<String>> = if let Some(m) = step.matcher {
        let mut texts = Vec::with_capacity(kept.len());
        for &(seg_idx, _, meta) in &kept {
            store
                .read_segment_bytes(
                    msg_idx,
                    seg_idx,
                    0,
                    meta.byte_len,
                    slice_buf,
                )
                .map_err(map_store_error)?;
            let raw = std::mem::take(slice_buf);
            let s = String::from_utf8(raw)
                .map_err(|_| IndexedPageError::Corrupt)?;
            texts.push(s);
        }
        let raw_refs: Vec<&str> = texts.iter().map(String::as_str).collect();
        let any_unsafe = kept.iter().any(|(_, _, meta)| meta.has_unsafe);
        let matched = if any_unsafe {
            scratch_clean.clear();
            let mut ranges = Vec::with_capacity(raw_refs.len());
            for &seg in &raw_refs {
                let start = scratch_clean.len();
                render::push_safe_body(scratch_clean, seg);
                ranges.push(start..scratch_clean.len());
            }
            let clean_refs: Vec<&str> = ranges
                .into_iter()
                .map(|range| &scratch_clean[range])
                .collect();
            m.matches_segments(&clean_refs)
        } else if let [only] = raw_refs.as_slice() {
            m.matches_str(only)
        } else {
            m.matches_segments(&raw_refs)
        };
        if !matched {
            return skip_or_invalid(step);
        }
        Some(texts)
    } else {
        None
    };
    if step.lookahead && step.offset == 0 {
        return Ok(StepOutcome::StopHere);
    }
    let mut total_chars = 0usize;
    for (idx, (_, _, meta)) in kept.iter().enumerate() {
        if idx > 0 {
            total_chars += 2;
        }
        total_chars += meta.safe_chars;
    }
    if step.offset >= total_chars {
        return Err(invalid_cursor_err(step.zh));
    }
    if step.lookahead {
        return Ok(StepOutcome::StopHere);
    }
    let win_end = step.offset.saturating_add(step.remaining).min(total_chars);
    let mut text = String::with_capacity(win_end - step.offset);
    let mut spans = step.include_spans.then(Vec::new);
    let mut pos = 0usize;
    for (idx, &(seg_idx, time, meta)) in kept.iter().enumerate() {
        if idx > 0 {
            let sep_start = pos;
            let sep_end = pos + 2;
            let o0 = sep_start.max(step.offset);
            let o1 = sep_end.min(win_end);
            if o0 < o1 {
                text.push_str(&"\n\n"[..o1 - o0]);
            }
            pos = sep_end;
        }
        let seg_start = pos;
        let seg_end = pos + meta.safe_chars;
        let o0 = seg_start.max(step.offset);
        let o1 = seg_end.min(win_end);
        if o0 < o1 {
            let want_start = o0 - seg_start;
            let want_end = o1 - seg_start;
            if let Some(texts) = &loaded_segments {
                let raw = texts[idx].as_str();
                if meta.all_safe_ascii {
                    if want_end > raw.len()
                        || !all_safe_ascii(
                            &raw.as_bytes()[want_start..want_end],
                        )
                    {
                        return Err(IndexedPageError::Corrupt);
                    }
                    text.push_str(&raw[want_start..want_end]);
                } else {
                    let (lo_char, lo_byte) =
                        checkpoint_floor_u32(&meta.checkpoints, want_start);
                    if lo_byte > raw.len()
                        || !raw.is_char_boundary(lo_byte)
                        || !push_safe_slice_from(
                            &mut text,
                            &raw[lo_byte..],
                            meta.has_unsafe,
                            want_start - lo_char,
                            want_end - lo_char,
                        )
                    {
                        return Err(IndexedPageError::Corrupt);
                    }
                }
            } else {
                extract_partial_segment(
                    store,
                    msg_idx,
                    seg_idx,
                    meta,
                    want_start..want_end,
                    slice_buf,
                    &mut text,
                )?;
            }
            if let Some(spans) = spans.as_mut() {
                spans.push(TextSpan {
                    start: o0,
                    end: o1,
                    date: time.map(|t| t.local_date().to_string()),
                });
            }
        }
        pos = seg_end;
        if pos >= win_end {
            break;
        }
    }
    Ok(StepOutcome::Emitted(Fragment {
        position: step.position,
        locator: format!("{}:{}", step.revision, step.position),
        role,
        text,
        start: step.offset,
        end: win_end,
        total_chars,
        truncated: step.offset != 0 || win_end < total_chars,
        text_spans: spans,
    }))
}

/// Paginates directly over a random-access backing store (such as a CLI disk
/// read cache) without loading all messages or full giant bodies into memory.
pub fn page_indexed_store(
    uri: &str,
    total_messages: usize,
    revision: &str,
    request: &Request,
    zh: bool,
    store: &mut impl IndexedReadStore,
) -> Result<Page, IndexedPageError> {
    let mut cursor = init_cursor(uri, total_messages, revision, request, zh)
        .map_err(IndexedPageError::Query)?;
    let (since_date, until_date) =
        cursor.options.date_bounds().ok_or_else(|| {
            IndexedPageError::Query(t("READ_OPTIONS_INVALID", zh, &[]).into())
        })?;
    let date_filtered = since_date.is_some() || until_date.is_some();
    let date_bounds =
        date_filtered.then(|| date_utc_bounds(since_date, until_date));
    let include_spans = !cursor.options.details;
    let matcher = cursor
        .options
        .keyword
        .as_ref()
        .map(|s| text::TextQuery::new(s, text::Mode::Phrase));
    let mut remaining = cursor.options.max_chars as usize;
    let mut messages = Vec::new();
    let mut next_cursor = None;
    let mut scratch_clean = String::new();
    let mut slice_buf = Vec::new();

    while (1..=total_messages).contains(&cursor.position) {
        let msg_idx = cursor.position - 1;
        if store.prefilter(msg_idx, cursor.options.role.as_deref(), date_bounds)
            == Prefilter::Skip
        {
            if cursor.offset != 0 {
                return Err(invalid_cursor_err(zh));
            }
            cursor.advance();
            continue;
        }
        let step = IndexedStepCtx {
            revision,
            position: cursor.position,
            offset: cursor.offset,
            remaining,
            lookahead: remaining == 0
                || messages.len() >= cursor.options.limit as usize,
            wanted_role: cursor.options.role.as_deref(),
            since_date,
            until_date,
            include_spans,
            matcher: matcher.as_ref(),
            zh,
        };
        let outcome = match store
            .load_message(msg_idx, cursor.options.order)
            .map_err(map_store_error)?
        {
            IndexedMessage::SmallDetails {
                role,
                safe_body,
                safe_chars,
                all_safe_ascii,
            } => Ok(eval_indexed_small_details(
                role,
                safe_body,
                safe_chars,
                all_safe_ascii,
                &step,
            )?),
            IndexedMessage::SmallVisible {
                role,
                has_unsafe,
                segments,
            } => Ok(eval_indexed_small_visible(
                role,
                has_unsafe,
                &segments,
                &step,
                &mut scratch_clean,
            )?),
            IndexedMessage::LargeVisible { role, segments } => {
                Err(LargeLoaded::Visible { role, segments })
            }
            IndexedMessage::LargeDetails {
                role,
                byte_len,
                safe_chars,
                all_safe_ascii,
                checkpoints,
            } => Err(LargeLoaded::Details {
                role,
                byte_len,
                safe_chars,
                all_safe_ascii,
                checkpoints,
            }),
        };
        let step_outcome = match outcome {
            Ok(done) => done,
            Err(LargeLoaded::Details {
                role,
                byte_len,
                safe_chars,
                all_safe_ascii,
                checkpoints,
            }) => eval_indexed_large_details(
                store,
                msg_idx,
                role,
                &IndexedSegmentMeta {
                    time_micros: None,
                    byte_len,
                    safe_chars,
                    all_safe_ascii,
                    has_unsafe: false,
                    checkpoints,
                },
                &step,
                &mut slice_buf,
            )?,
            Err(LargeLoaded::Visible { role, segments }) => {
                eval_indexed_large_visible(
                    store,
                    msg_idx,
                    role,
                    &segments,
                    &step,
                    &mut scratch_clean,
                    &mut slice_buf,
                )?
            }
        };
        match step_outcome {
            StepOutcome::Skip => cursor.advance(),
            StepOutcome::StopHere => {
                next_cursor =
                    Some(cursor.encode().map_err(IndexedPageError::Query)?);
                break;
            }
            StepOutcome::Emitted(fragment) => {
                let end = fragment.end;
                let total_chars = fragment.total_chars;
                let length = end - fragment.start;
                messages.push(fragment);
                remaining -= length;
                if end < total_chars {
                    cursor.offset = end;
                    next_cursor =
                        Some(cursor.encode().map_err(IndexedPageError::Query)?);
                    break;
                }
                cursor.advance();
            }
        }
    }

    Ok(Page {
        uri: cursor.uri,
        revision: revision.to_owned(),
        total_messages,
        options: cursor.options,
        messages,
        next_cursor,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::Stats;

    fn millis(iso: &str) -> (i64, String) {
        let ts: Timestamp = iso.parse().unwrap();
        (ts.as_millisecond(), ts.local_date().to_string())
    }

    fn session(messages: Vec<Message>) -> SessionData {
        SessionData {
            extra: serde_json::Map::default(),
            id: "s1".into(),
            title: "t".into(),
            slug: serde_json::Value::Null,
            directory: serde_json::Value::Null,
            version: serde_json::Value::Null,
            time_created: 1,
            time_updated: 1,
            summary_files: serde_json::Value::Null,
            metadata: None,
            stats: Stats {
                message_count: messages.len(),
                ..Stats::default()
            },
            messages,
        }
    }

    #[test]
    fn date_filter_selects_segments_excludes_undated_and_preserves_positions() {
        let (t1, d1) = millis("2026-01-10T12:00:00Z");
        let (t2, d2) = millis("2026-01-14T12:00:00Z");
        let (t3, d3) = millis("2026-01-16T12:00:00Z");
        let (t4, _d4) = millis("2026-01-20T12:00:00Z");
        assert!(d1 < d2 && d2 < d3);

        let mut inferred = Message::new(
            "m3".into(),
            "assistant",
            t2,
            vec![Part::text("inferred-text".into(), t2)],
        );
        inferred.inferred_time = true;

        let data = session(vec![
            Message::new(
                "m1".into(),
                "user",
                t1,
                vec![Part::text("too-early".into(), t1)],
            ),
            Message::new(
                "m2".into(),
                "assistant",
                t2,
                vec![
                    Part::text("early-seg".into(), t1),
                    Part::text("undated-seg".into(), 0),
                    Part::text("keep-one".into(), t2),
                    Part::text("keep-two".into(), t3),
                    Part::text("late-seg".into(), t4),
                ],
            ),
            inferred,
            Message::new(
                "m4".into(),
                "user",
                t3,
                vec![Part::text("in-range-msg".into(), t3)],
            ),
        ]);

        let first = page(
            "codex://s1",
            &data,
            &Request::Start(Options {
                order: Order::Asc,
                max_chars: 10,
                since: Some(d2.clone()),
                until: Some(d3),
                ..Options::default()
            }),
            false,
        )
        .unwrap();

        assert_eq!(first.total_messages, 4);
        assert_eq!(first.messages.len(), 1);
        assert_eq!(first.messages[0].position, 2);
        assert_eq!(first.messages[0].locator, format!("{}:2", first.revision));
        assert_eq!(first.messages[0].text, "keep-one\n\n");
        let spans = first.messages[0].text_spans.as_ref().unwrap();
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].date.as_deref(), Some(d2.as_str()));

        let second = page(
            "codex://s1",
            &data,
            &Request::Continue(first.next_cursor.unwrap()),
            false,
        )
        .unwrap();
        assert_eq!(second.messages.len(), 2);
        assert_eq!(second.messages[0].position, 2);
        assert_eq!(second.messages[0].text, "keep-two");
        assert_eq!(second.messages[1].position, 4);
        assert_eq!(second.messages[1].text, "in");

        let third = page(
            "codex://s1",
            &data,
            &Request::Continue(second.next_cursor.unwrap()),
            false,
        )
        .unwrap();
        assert_eq!(third.messages.len(), 1);
        assert_eq!(third.messages[0].position, 4);
        assert_eq!(third.messages[0].text, "-range-msg");
        assert!(third.next_cursor.is_none());
    }

    #[test]
    fn options_omits_unset_dates_and_rejects_invalid_combinations() {
        let value = serde_json::to_value(Options::default()).unwrap();
        let object = value.as_object().unwrap();
        assert!(!object.contains_key("since"));
        assert!(!object.contains_key("until"));

        let legacy: Options = serde_json::from_str(
            r#"{"limit":20,"max_chars":12000,"order":"desc","role":null,"keyword":null,"details":false}"#,
        )
        .unwrap();
        assert!(legacy.since.is_none() && legacy.until.is_none());

        let with_details = Options {
            details: true,
            since: Some("2026-01-14".into()),
            ..Options::default()
        };
        assert!(!with_details.valid());

        let reversed = Options {
            since: Some("2026-01-16".into()),
            until: Some("2026-01-14".into()),
            ..Options::default()
        };
        assert!(!reversed.valid());

        let bad_format = Options {
            since: Some("2026-02-30".into()),
            ..Options::default()
        };
        assert!(!bad_format.valid());
    }

    #[test]
    fn page_with_revision_matches_page_and_detects_stale_cursor() {
        let data = session(vec![
            Message::new(
                "m1".into(),
                "user",
                1,
                vec![Part::text("first".into(), 1)],
            ),
            Message::new(
                "m2".into(),
                "assistant",
                2,
                vec![Part::text("second".into(), 2)],
            ),
        ]);
        let rev = context::revision(&data).unwrap();
        let req = Request::Start(Options {
            limit: 1,
            order: Order::Asc,
            ..Options::default()
        });
        let direct = page("codex://s1", &data, &req, false).unwrap();
        let cached =
            page_with_revision("codex://s1", &data, &rev, &req, false).unwrap();
        assert_eq!(
            serde_json::to_value(&direct).unwrap(),
            serde_json::to_value(&cached).unwrap()
        );
        let err = page_with_revision(
            "codex://s1",
            &data,
            "different-rev",
            &Request::Continue(cached.next_cursor.unwrap()),
            false,
        )
        .err()
        .unwrap();
        assert_eq!(err.to_string(), t("READ_CURSOR_STALE", false, &[]));
    }

    #[test]
    fn giant_message_pagination_matches_reference_across_ascii_cjk_and_controls()
     {
        let (t1, _) = millis("2026-01-15T12:00:00Z");
        let ascii_big = "abcdefghij\n".repeat(4_000);
        let mixed_big = format!(
            "{}{}{}",
            "中文😺\u{202e}\x00\r\u{0085}\u{061c}\u{2066}A\tB\n".repeat(2_500),
            "tail-ascii-run-".repeat(200),
            "末尾🎉"
        );
        let multi_part = Message::new(
            "m3".into(),
            "assistant",
            t1,
            vec![
                Part::text("\x00\u{202e}".into(), t1),
                Part::text(mixed_big, t1),
                Part::text("final\tpart".into(), t1),
            ],
        );
        let data = session(vec![
            Message::new(
                "m1".into(),
                "user",
                t1,
                vec![Part::text(ascii_big, t1)],
            ),
            Message::new(
                "m2".into(),
                "assistant",
                t1,
                vec![Part::text("\x00".into(), t1)],
            ),
            multi_part,
        ]);
        let rev = context::revision(&data).unwrap();
        let mut read_cache = ReadCache::default();

        for order in [Order::Asc, Order::Desc] {
            for details in [false, true] {
                let mut req = Request::Start(Options {
                    limit: 2,
                    max_chars: 7_777,
                    order,
                    details,
                    ..Options::default()
                });
                let mut reassembled: HashMap<usize, String> = HashMap::new();
                loop {
                    let p_cached = page_with_cache(
                        "codex://s1",
                        &data,
                        &rev,
                        &req,
                        &mut read_cache,
                        false,
                    )
                    .unwrap();
                    let p_direct = page_with_revision(
                        "codex://s1",
                        &data,
                        &rev,
                        &req,
                        false,
                    )
                    .unwrap();
                    let mut mem_store = MemIndexedStore::new(&data, details);
                    let p_indexed = page_indexed_store(
                        "codex://s1",
                        data.messages.len(),
                        &rev,
                        &req,
                        false,
                        &mut mem_store,
                    )
                    .ok()
                    .unwrap();
                    let v_cached = serde_json::to_value(&p_cached).unwrap();
                    assert_eq!(
                        v_cached,
                        serde_json::to_value(&p_direct).unwrap()
                    );
                    assert_eq!(
                        v_cached,
                        serde_json::to_value(&p_indexed).unwrap()
                    );
                    for frag in &p_cached.messages {
                        reassembled
                            .entry(frag.position)
                            .or_default()
                            .push_str(&frag.text);
                    }
                    let Some(next) = p_cached.next_cursor else {
                        break;
                    };
                    req = Request::Continue(next);
                }
                // Message 2 has only a single unsafe char -> skipped completely.
                assert!(!reassembled.contains_key(&2));
                assert_eq!(
                    reassembled[&1],
                    render::safe_body(
                        data.messages[0].parts[0].content().unwrap().trim()
                    )
                );
                let expected_m3 = if details {
                    render::reader_message(&data.messages[2], true)
                } else {
                    let mut expected = String::new();
                    for (i, (seg, _)) in
                        transcript::visible_segments(&data.messages[2])
                            .into_iter()
                            .enumerate()
                    {
                        if i > 0 {
                            expected.push_str("\n\n");
                        }
                        render::push_safe_body(&mut expected, &seg);
                    }
                    expected
                };
                assert_eq!(reassembled[&3], expected_m3);
            }
        }
    }

    #[test]
    fn match_handles_ascii_unicode_phrases_cross_segment_and_unsafe_split() {
        let data = session(vec![
            Message::new(
                "m1".into(),
                "user",
                1,
                vec![Part::text("plain unrelated text".into(), 1)],
            ),
            Message::new(
                "m2".into(),
                "assistant",
                2,
                vec![Part::text("hel\x00lo world".into(), 2)],
            ),
            Message::new(
                "m3".into(),
                "user",
                3,
                vec![
                    Part::text("alpha".into(), 3),
                    Part::text("beta".into(), 3),
                ],
            ),
            Message::new(
                "m4".into(),
                "assistant",
                4,
                vec![Part::text("İstanbul \u{212a}elvin 中文匹配".into(), 4)],
            ),
            Message::new(
                "m5".into(),
                "user",
                5,
                vec![Part::text("beta alpha".into(), 5)],
            ),
        ]);
        let rev = context::revision(&data).unwrap();
        let mut cache = ReadCache::default();

        for (keyword, expected_positions) in [
            ("hello", vec![2]),
            ("alpha beta", vec![3]),
            ("istanbul", vec![4]),
            ("kelvin", vec![4]),
            ("中文匹配", vec![4]),
        ] {
            let p = page_with_cache(
                "codex://s1",
                &data,
                &rev,
                &Request::Start(Options {
                    order: Order::Asc,
                    keyword: Some(keyword.into()),
                    ..Options::default()
                }),
                &mut cache,
                false,
            )
            .unwrap();
            let got: Vec<usize> =
                p.messages.iter().map(|m| m.position).collect();
            assert_eq!(got, expected_positions, "keyword={keyword}");
        }
    }

    struct MemIndexedStore<'a> {
        data: &'a SessionData,
        details: bool,
        bodies: Vec<Vec<String>>,
    }

    impl<'a> MemIndexedStore<'a> {
        fn new(data: &'a SessionData, details: bool) -> Self {
            let bodies = data
                .messages
                .iter()
                .map(|m| {
                    if details {
                        vec![render::reader_message(m, true)]
                    } else {
                        transcript::visible_segments(m)
                            .into_iter()
                            .map(|(text, _)| text.into_owned())
                            .collect()
                    }
                })
                .collect();
            Self {
                data,
                details,
                bodies,
            }
        }
    }

    impl IndexedReadStore for MemIndexedStore<'_> {
        fn prefilter(
            &self,
            msg_idx: usize,
            wanted_role: Option<&str>,
            _date_bounds: Option<(Option<i64>, Option<i64>)>,
        ) -> Prefilter {
            if wanted_role
                .is_some_and(|w| w != self.data.messages[msg_idx].role)
            {
                return Prefilter::Skip;
            }
            Prefilter::Check
        }

        fn load_message(
            &mut self,
            msg_idx: usize,
            _order: Order,
        ) -> Result<IndexedMessage<'_>, IndexedStoreError> {
            let m = &self.data.messages[msg_idx];
            if self.details {
                let body = &self.bodies[msg_idx][0];
                let meta = analyze_already_safe_for_store(body, true);
                if body.len() >= CHECKPOINT_MIN_BYTES {
                    Ok(IndexedMessage::LargeDetails {
                        role: m.role.clone(),
                        byte_len: u32::try_from(body.len()).unwrap(),
                        safe_chars: meta.safe_chars,
                        all_safe_ascii: meta.all_safe_ascii,
                        checkpoints: meta.checkpoints,
                    })
                } else {
                    Ok(IndexedMessage::SmallDetails {
                        role: &m.role,
                        safe_body: body.as_str(),
                        safe_chars: meta.safe_chars,
                        all_safe_ascii: meta.all_safe_ascii,
                    })
                }
            } else {
                let total_bytes: usize =
                    self.bodies[msg_idx].iter().map(String::len).sum();
                let seg_times: Vec<Option<i64>> =
                    transcript::visible_segments(m)
                        .into_iter()
                        .map(|(_, t)| t.map(Timestamp::as_microsecond))
                        .collect();
                if total_bytes >= CHECKPOINT_MIN_BYTES {
                    let segments = self.bodies[msg_idx]
                        .iter()
                        .zip(seg_times)
                        .map(|(text, time_micros)| {
                            let meta = analyze_for_store(text, true);
                            IndexedSegmentMeta {
                                time_micros,
                                byte_len: u32::try_from(text.len()).unwrap(),
                                safe_chars: meta.safe_chars,
                                all_safe_ascii: meta.all_safe_ascii,
                                has_unsafe: meta.has_unsafe,
                                checkpoints: meta.checkpoints,
                            }
                        })
                        .collect();
                    Ok(IndexedMessage::LargeVisible {
                        role: m.role.clone(),
                        segments,
                    })
                } else {
                    let has_unsafe = self.bodies[msg_idx]
                        .iter()
                        .any(|s| has_unsafe_bytes(s));
                    let segments = self.bodies[msg_idx]
                        .iter()
                        .zip(seg_times)
                        .map(|(text, time_micros)| (text.as_str(), time_micros))
                        .collect();
                    Ok(IndexedMessage::SmallVisible {
                        role: &m.role,
                        has_unsafe,
                        segments,
                    })
                }
            }
        }

        fn read_segment_bytes(
            &mut self,
            msg_idx: usize,
            seg_idx: usize,
            byte_start: u32,
            byte_len: u32,
            out: &mut Vec<u8>,
        ) -> Result<(), IndexedStoreError> {
            let raw = self.bodies[msg_idx][seg_idx].as_bytes();
            let start = byte_start as usize;
            let end = start + byte_len as usize;
            out.clear();
            out.extend_from_slice(&raw[start..end]);
            Ok(())
        }
    }

    #[test]
    fn read_cache_caches_tool_details_and_matches_direct_across_pages() {
        let large_cjk = "中文工具输出😺line-1234567890\n".repeat(4_000);
        let msg = Message::new(
            "m1".into(),
            "assistant",
            10,
            vec![
                Part::text("intro".into(), 10),
                Part::tool(
                    "bash",
                    "call-1",
                    serde_json::json!({
                        "input": {"cmd": "cat big.txt"},
                        "output": large_cjk,
                    }),
                    11,
                ),
            ],
        );
        let data = session(vec![msg]);
        let rev = context::revision(&data).unwrap();
        let mut cache = ReadCache::default();
        let mut req = Request::Start(Options {
            order: Order::Asc,
            max_chars: 11_111,
            details: true,
            ..Options::default()
        });
        let mut pages = 0usize;
        let mut reassembled = String::new();
        loop {
            let p_cached = page_with_cache(
                "codex://s1",
                &data,
                &rev,
                &req,
                &mut cache,
                false,
            )
            .unwrap();
            let p_direct =
                page_with_revision("codex://s1", &data, &rev, &req, false)
                    .unwrap();
            assert_eq!(
                serde_json::to_value(&p_cached).unwrap(),
                serde_json::to_value(&p_direct).unwrap()
            );
            assert!(cache.details_rendered.contains_key(&0));
            assert!(!cache.details_rendered[&0].info.checkpoints.is_empty());
            for frag in &p_cached.messages {
                reassembled.push_str(&frag.text);
            }
            pages += 1;
            let Some(next) = p_cached.next_cursor else {
                break;
            };
            req = Request::Continue(next);
        }
        assert!(pages > 5);
        assert_eq!(
            reassembled,
            render::reader_message(&data.messages[0], true)
        );
    }

    #[test]
    fn clean_utf8_skip_and_single_pass_analyze_match_char_indices() {
        let sample = format!(
            "{}{}{}",
            "中文😺ab\n".repeat(3_000),
            "pure-ascii-block-".repeat(300),
            "🎉尾"
        );
        let info = analyze_segment(&sample, true);
        let expected_chars: Vec<(usize, char)> =
            sample.char_indices().collect();
        assert_eq!(info.safe_chars, expected_chars.len());
        assert!(!info.has_unsafe);
        assert!(!info.all_safe_ascii);
        assert!(!info.checkpoints.is_empty());
        for (idx, &cp_byte) in info.checkpoints.iter().enumerate() {
            let char_pos = (idx + 1) * CHECKPOINT_STRIDE;
            assert_eq!(cp_byte, expected_chars[char_pos].0);
        }
        for skip in [0, 1, 2, 3, 7, 8, 9, 15, 16, 17, 100, expected_chars.len()]
        {
            let expected_byte =
                expected_chars.get(skip).map_or(sample.len(), |&(b, _)| b);
            assert_eq!(
                skip_clean_utf8_chars(sample.as_bytes(), skip),
                Some(expected_byte),
                "skip={skip}"
            );
        }
        assert_eq!(
            skip_clean_utf8_chars(sample.as_bytes(), expected_chars.len() + 1),
            None
        );
        for pad in 0..8 {
            let aligned = format!("{}完整正文😺最后的请求", "a".repeat(pad));
            let analyzed = analyze_segment(&aligned, false);
            assert_eq!(analyzed.safe_chars, aligned.chars().count());
            assert!(!analyzed.has_unsafe);
        }
    }
}
