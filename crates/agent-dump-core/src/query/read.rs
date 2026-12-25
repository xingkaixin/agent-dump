use crate::output::{i18n::t, render};
use crate::query::{context, text, transcript};
use crate::session::{Message, Part, SessionData, timestamp::Timestamp};
use jiff::civil::Date;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt::Write;

const CACHE_MIN_BYTES: usize = 4096;
const CHECKPOINT_MIN_BYTES: usize = 32_768;
const CHECKPOINT_STRIDE: usize = 16_384;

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
    checkpoints: Vec<(usize, usize)>,
}

/// Reusable per-session index of segment lengths and UTF-8 checkpoints so
/// multi-page reads of giant messages avoid re-scanning the entire message.
#[derive(Default)]
pub struct ReadCache {
    visible: HashMap<usize, Vec<SegmentInfo>>,
    details_plain: HashMap<usize, Vec<SegmentInfo>>,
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
}

pub struct StoredSegment {
    pub text: String,
    pub time_micros: Option<i64>,
}

pub enum StoredMessage {
    Visible {
        role: String,
        segments: Vec<StoredSegment>,
    },
    Details {
        role: String,
        safe_body: String,
    },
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

fn has_unsafe_bytes(text: &str) -> bool {
    let bytes = text.as_bytes();
    if all_safe_ascii(bytes) {
        return false;
    }
    let mut i = 0;
    while i < bytes.len() {
        let (step, safe) = utf8_char_step(bytes, i);
        if !safe {
            return true;
        }
        i += step;
    }
    false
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
    let mut has_unsafe = false;
    let mut next_cp = CHECKPOINT_STRIDE;
    let mut i = 0;
    while i < bytes.len() {
        let (step, safe) = utf8_char_step(bytes, i);
        if safe {
            if want_checkpoints && safe_chars == next_cp {
                checkpoints.push((safe_chars, i));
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
    let bytes = text.as_bytes();
    let (mut cur_char, mut i) = if info.checkpoints.is_empty() {
        (0, 0)
    } else {
        let idx = info.checkpoints.partition_point(|&(c, _)| c <= start_char);
        if idx == 0 {
            (0, 0)
        } else {
            info.checkpoints[idx - 1]
        }
    };
    while cur_char < start_char && i < bytes.len() {
        let (step, safe) = utf8_char_step(bytes, i);
        if safe {
            cur_char += 1;
        }
        i += step;
    }
    let mut run_start = None;
    while cur_char < end_char && i < bytes.len() {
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
}

fn slice_already_safe(body: &str, start_char: usize, take: usize) -> String {
    if body.is_ascii() {
        let end = start_char.saturating_add(take).min(body.len());
        return body[start_char..end].to_owned();
    }
    let mut start_byte = body.len();
    let mut end_byte = body.len();
    let target_end = start_char.saturating_add(take);
    for (idx, (byte_idx, _)) in body.char_indices().enumerate() {
        if idx == start_char {
            start_byte = byte_idx;
        }
        if idx == target_end {
            end_byte = byte_idx;
            break;
        }
    }
    if start_byte >= end_byte {
        String::new()
    } else {
        body[start_byte..end_byte].to_owned()
    }
}

fn char_count_fast(text: &str) -> usize {
    if text.is_ascii() {
        text.len()
    } else {
        text.chars().count()
    }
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

fn eval_segment_slice(
    role: &str,
    all_segments: &[(&str, Option<Timestamp>)],
    include_spans: bool,
    step: &PageStepCtx<'_>,
    cache_slot: Option<&mut HashMap<usize, Vec<SegmentInfo>>>,
    msg_idx: usize,
    scratch_clean: &mut String,
) -> crate::Result<StepOutcome> {
    let date_filtered = step.since_date.is_some() || step.until_date.is_some();
    let mut kept_indices = Vec::with_capacity(all_segments.len());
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
        kept_indices.push(seg_idx);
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
    if step.lookahead && step.offset == 0 {
        return Ok(StepOutcome::StopHere);
    }

    let raw_bytes: usize = all_segments.iter().map(|(s, _)| s.len()).sum();
    let owned_infos;
    let all_infos: Option<&[SegmentInfo]> = if let Some(map) = cache_slot
        && raw_bytes >= CACHE_MIN_BYTES
    {
        Some(map.entry(msg_idx).or_insert_with(|| {
            all_segments
                .iter()
                .map(|(s, _)| analyze_segment(s, true))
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
                .map(|&idx| analyze_segment(all_segments[idx].0, false))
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
    let length = char_count_fast(&text);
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
            scratch_clean,
        );
    }
    let body = render::reader_message(message, true);
    if body.is_empty() || step.matcher.is_some_and(|m| !m.matches_str(&body)) {
        if step.offset != 0 {
            return Err(t("READ_CURSOR_INVALID", step.zh, &[]).into());
        }
        return Ok(StepOutcome::Skip);
    }
    let total_chars = char_count_fast(&body);
    if step.offset >= total_chars {
        return Err(t("READ_CURSOR_INVALID", step.zh, &[]).into());
    }
    if step.lookahead {
        return Ok(StepOutcome::StopHere);
    }
    let text = slice_already_safe(&body, step.offset, step.remaining);
    let length = char_count_fast(&text);
    let end = step.offset + length;
    Ok(StepOutcome::Emitted(Fragment {
        position: step.position,
        locator: format!("{}:{}", step.revision, step.position),
        role: message.role.clone(),
        text,
        start: step.offset,
        end,
        total_chars,
        truncated: step.offset != 0 || end < total_chars,
        text_spans: None,
    }))
}

fn eval_visible_message<'a>(
    message: &'a Message,
    msg_idx: usize,
    step: &PageStepCtx<'_>,
    mut cache: Option<&mut ReadCache>,
    borrowed_segs: &mut Vec<(&'a str, Option<Timestamp>)>,
    scratch_clean: &mut String,
) -> crate::Result<StepOutcome> {
    if !message.extra.contains_key("content")
        && step.since_date.is_none()
        && step.until_date.is_none()
        && let Some(matcher) = step.matcher
    {
        // Zero-allocation fast path for unfiltered `--match` over standard messages.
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
    }
    let cache_slot = cache.map(|c| &mut c.visible);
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
            cache_slot,
            msg_idx,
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
    eval_segment_slice(
        &message.role,
        borrowed_segs,
        true,
        step,
        cache_slot,
        msg_idx,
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

/// Paginates directly over a random-access backing store (such as a CLI disk
/// read cache) without loading all messages of a session into memory.
pub fn page_indexed(
    uri: &str,
    total_messages: usize,
    revision: &str,
    request: &Request,
    zh: bool,
    mut load_role: impl FnMut(usize) -> crate::Result<Option<String>>,
    mut load_message: impl FnMut(usize, bool) -> crate::Result<StoredMessage>,
) -> crate::Result<Page> {
    let mut cursor = init_cursor(uri, total_messages, revision, request, zh)?;
    let (since_date, until_date) = cursor
        .options
        .date_bounds()
        .ok_or_else(|| t("READ_OPTIONS_INVALID", zh, &[]))?;
    let date_filtered = since_date.is_some() || until_date.is_some();
    let matcher = cursor
        .options
        .keyword
        .as_ref()
        .map(|s| text::TextQuery::new(s, text::Mode::Phrase));
    let mut remaining = cursor.options.max_chars as usize;
    let mut messages = Vec::new();
    let mut next_cursor = None;
    let mut scratch_clean = String::new();

    while (1..=total_messages).contains(&cursor.position) {
        let msg_idx = cursor.position - 1;
        if let Some(wanted_role) = cursor.options.role.as_deref()
            && let Some(role) = load_role(msg_idx)?
            && role != wanted_role
        {
            if cursor.offset != 0 {
                return Err(t("READ_CURSOR_INVALID", zh, &[]).into());
            }
            cursor.advance();
            continue;
        }
        let loaded = load_message(msg_idx, cursor.options.details)?;
        let role = match &loaded {
            StoredMessage::Visible { role, .. }
            | StoredMessage::Details { role, .. } => role,
        };
        if cursor
            .options
            .role
            .as_deref()
            .is_some_and(|wanted| wanted != role)
        {
            if cursor.offset != 0 {
                return Err(t("READ_CURSOR_INVALID", zh, &[]).into());
            }
            cursor.advance();
            continue;
        }
        let lookahead =
            remaining == 0 || messages.len() >= cursor.options.limit as usize;

        match loaded {
            StoredMessage::Details { role, safe_body } => {
                if safe_body.is_empty()
                    || matcher
                        .as_ref()
                        .is_some_and(|m| !m.matches_str(&safe_body))
                {
                    if cursor.offset != 0 {
                        return Err(t("READ_CURSOR_INVALID", zh, &[]).into());
                    }
                    cursor.advance();
                    continue;
                }
                if lookahead && cursor.offset == 0 {
                    next_cursor = Some(cursor.encode()?);
                    break;
                }
                let total_chars = char_count_fast(&safe_body);
                if cursor.offset >= total_chars {
                    return Err(t("READ_CURSOR_INVALID", zh, &[]).into());
                }
                if lookahead {
                    next_cursor = Some(cursor.encode()?);
                    break;
                }
                let text =
                    slice_already_safe(&safe_body, cursor.offset, remaining);
                let length = char_count_fast(&text);
                let end = cursor.offset + length;
                messages.push(Fragment {
                    position: cursor.position,
                    locator: format!("{revision}:{}", cursor.position),
                    role,
                    text,
                    start: cursor.offset,
                    end,
                    total_chars,
                    truncated: cursor.offset != 0 || end < total_chars,
                    text_spans: None,
                });
                remaining -= length;
                if end < total_chars {
                    cursor.offset = end;
                    next_cursor = Some(cursor.encode()?);
                    break;
                }
                cursor.advance();
            }
            StoredMessage::Visible { role, segments } => {
                let mut kept: Vec<(&str, Option<Timestamp>)> =
                    Vec::with_capacity(segments.len());
                let mut raw_refs: Vec<&str> =
                    Vec::with_capacity(segments.len());
                for seg in &segments {
                    let time = seg
                        .time_micros
                        .and_then(|m| Timestamp::from_microsecond(m).ok());
                    if date_filtered
                        && !date_matches(
                            time.map(Timestamp::local_date),
                            since_date,
                            until_date,
                        )
                    {
                        continue;
                    }
                    kept.push((seg.text.as_str(), time));
                    raw_refs.push(seg.text.as_str());
                }
                let non_empty = segments_non_empty(&raw_refs);
                let matched = non_empty
                    && matcher.as_ref().is_none_or(|m| {
                        segments_match_query(
                            m,
                            &raw_refs,
                            None,
                            &mut scratch_clean,
                        )
                    });
                if !matched {
                    if cursor.offset != 0 {
                        return Err(t("READ_CURSOR_INVALID", zh, &[]).into());
                    }
                    cursor.advance();
                    continue;
                }
                if lookahead && cursor.offset == 0 {
                    next_cursor = Some(cursor.encode()?);
                    break;
                }
                let infos: Vec<SegmentInfo> = kept
                    .iter()
                    .map(|(s, _)| analyze_segment(s, false))
                    .collect();
                let info_refs: Vec<&SegmentInfo> = infos.iter().collect();
                let total_chars = total_chars_of_infos(&info_refs);
                if cursor.offset >= total_chars {
                    return Err(t("READ_CURSOR_INVALID", zh, &[]).into());
                }
                if lookahead {
                    next_cursor = Some(cursor.encode()?);
                    break;
                }
                let joined: Vec<(&str, Option<Timestamp>, &SegmentInfo)> = kept
                    .iter()
                    .zip(infos.iter())
                    .map(|(&(s, t), info)| (s, t, info))
                    .collect();
                let (total_chars, text, spans) = extract_from_segments(
                    &joined,
                    cursor.offset,
                    remaining,
                    true,
                );
                let length = char_count_fast(&text);
                let end = cursor.offset + length;
                messages.push(Fragment {
                    position: cursor.position,
                    locator: format!("{revision}:{}", cursor.position),
                    role,
                    text,
                    start: cursor.offset,
                    end,
                    total_chars,
                    truncated: cursor.offset != 0 || end < total_chars,
                    text_spans: spans,
                });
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
                    let p_indexed = page_indexed(
                        "codex://s1",
                        data.messages.len(),
                        &rev,
                        &req,
                        false,
                        |idx| Ok(Some(data.messages[idx].role.clone())),
                        |idx, det| {
                            let m = &data.messages[idx];
                            if det {
                                Ok(StoredMessage::Details {
                                    role: m.role.clone(),
                                    safe_body: render::reader_message(m, true),
                                })
                            } else {
                                let segments = transcript::visible_segments(m)
                                    .into_iter()
                                    .map(|(text, time)| StoredSegment {
                                        text: text.into_owned(),
                                        time_micros: time
                                            .map(Timestamp::as_microsecond),
                                    })
                                    .collect();
                                Ok(StoredMessage::Visible {
                                    role: m.role.clone(),
                                    segments,
                                })
                            }
                        },
                    )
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
}
