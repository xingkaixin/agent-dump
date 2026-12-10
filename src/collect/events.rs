use crate::collect::model::{BundleMessage, Event};
use agent_dump_core::output::render;
use agent_dump_core::query::text as query_text;
use agent_dump_core::query::transcript::visible_segments;
use agent_dump_core::session::SessionData;
use agent_dump_core::session::timestamp::Timestamp;
use jiff::civil::Date;
use std::collections::{BTreeMap, HashSet};
use std::sync::LazyLock;

fn ignore_regex() -> &'static regex::Regex {
    static IGNORE: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(concat!(
            r"(?i)^(?:hi|hello|thanks|thank you|",
            r"你好|您好|好的|收到|明白|嗯嗯|ok|okay)[!！,.，。?？\s]*$"
        ))
        .unwrap()
    });
    &IGNORE
}

fn is_ignored_greeting(raw: &str, ignore: &regex::Regex) -> bool {
    let mut normalized = String::new();
    let mut prev_ws = false;
    let mut saw_non_ws = false;
    for c in raw.chars() {
        if query_text::whitespace(c) {
            if saw_non_ws {
                prev_ws = true;
            }
        } else {
            if prev_ws {
                if normalized.len() < 16 {
                    normalized.push(' ');
                }
                prev_ws = false;
            }
            saw_non_ws = true;
            if normalized.len() >= 16 {
                if !matches!(
                    c,
                    '!' | '！' | ',' | '.' | '，' | '。' | '?' | '？'
                ) {
                    return false;
                }
            } else {
                normalized.push(c);
            }
        }
    }
    !saw_non_ws || ignore.is_match(&normalized)
}

pub fn extract(
    data: &SessionData,
    range: &std::ops::RangeInclusive<Date>,
    plan_chunks: bool,
) -> BTreeMap<Date, Vec<Vec<Event>>> {
    let ignore = ignore_regex();
    let mut dates: BTreeMap<Date, (Vec<Vec<Event>>, usize)> = BTreeMap::new();
    for message in &data.messages {
        if !matches!(message.role.as_str(), "user" | "assistant") {
            continue;
        }
        let mut seen = HashSet::new();
        let segments = visible_segments(message);
        let repeated = segments.len() > 1;
        let overhead = Event {
            role: message.role.clone(),
            text: String::new(),
        }
        .render()
        .chars()
        .count()
            + 1;
        for (text, time) in segments {
            let Some(date) = time
                .map(Timestamp::local_date)
                .filter(|date| range.contains(date))
            else {
                continue;
            };
            if !plan_chunks {
                if dates.contains_key(&date)
                    || is_ignored_greeting(&text, ignore)
                {
                    continue;
                }
                dates.entry(date).or_default();
                continue;
            }
            let text = query_text::normalize(&text);
            if text.is_empty()
                || ignore.is_match(&text)
                || (repeated
                    && !seen.insert((
                        time.map(Timestamp::as_microsecond),
                        caseless::default_case_fold_str(&text),
                    )))
            {
                continue;
            }
            let (chunks, size) = dates.entry(date).or_default();
            if chunks.is_empty() {
                chunks.push(Vec::new());
            }
            let mut rest = text.as_str();
            while !rest.is_empty() {
                let available = 3200usize.saturating_sub(*size + overhead);
                if !chunks.last().unwrap().is_empty()
                    && (available == 0
                        || (rest.len() > available
                            && rest.char_indices().nth(available).is_some()))
                {
                    chunks.push(Vec::new());
                    *size = 0;
                }
                let take = 3200 - *size - overhead;
                let (split_byte, taken_chars) = if rest.len() <= take {
                    (rest.len(), rest.chars().count())
                } else {
                    let mut count = 0;
                    let mut byte = rest.len();
                    for (idx, _) in rest.char_indices() {
                        if count == take {
                            byte = idx;
                            break;
                        }
                        count += 1;
                    }
                    (byte, count)
                };
                let (fragment, tail) = rest.split_at(split_byte);
                rest = tail;
                *size += overhead + taken_chars;
                chunks.last_mut().unwrap().push(Event {
                    role: message.role.clone(),
                    text: fragment.to_owned(),
                });
            }
        }
    }
    dates
        .into_iter()
        .map(|(date, (chunks, _))| (date, chunks))
        .collect()
}

pub fn extract_bundle(
    data: &SessionData,
    range: &std::ops::RangeInclusive<Date>,
) -> BTreeMap<Date, Vec<BundleMessage>> {
    let ignore = ignore_regex();
    let mut dates: BTreeMap<Date, Vec<BundleMessage>> = BTreeMap::new();
    for (index, message) in data.messages.iter().enumerate() {
        if !matches!(message.role.as_str(), "user" | "assistant") {
            continue;
        }
        let segments = visible_segments(message);
        let repeated = segments.len() > 1;
        let mut seen = HashSet::new();
        let mut per_date: BTreeMap<Date, Vec<String>> = BTreeMap::new();
        for (text, time) in segments {
            let Some(date) = time
                .map(Timestamp::local_date)
                .filter(|date| range.contains(date))
            else {
                continue;
            };
            let normalized = query_text::normalize(&text);
            if normalized.is_empty()
                || ignore.is_match(&normalized)
                || (repeated
                    && !seen.insert((
                        time.map(Timestamp::as_microsecond),
                        caseless::default_case_fold_str(&normalized),
                    )))
            {
                continue;
            }
            let safe = render::safe_body(&text);
            let trimmed = safe.trim();
            if !trimmed.is_empty() {
                per_date.entry(date).or_default().push(trimmed.to_owned());
            }
        }
        let position = index + 1;
        for (date, parts) in per_date {
            dates.entry(date).or_default().push(BundleMessage {
                position,
                role: message.role.clone(),
                text: parts.join("\n\n"),
            });
        }
    }
    dates
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_dump_core::session::{Message, Part, Stats, TextPart};
    use serde_json::json;

    fn millis(iso: &str) -> (i64, Date) {
        let ts: Timestamp = iso.parse().unwrap();
        (ts.as_millisecond(), ts.local_date())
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
    fn extract_bundle_slices_dates_excludes_non_visible_and_keeps_positions() {
        let (t1, d1) = millis("2026-01-14T12:00:00Z");
        let (t2, d2) = millis("2026-01-15T12:00:00Z");
        let (t3, _d3) = millis("2026-01-20T12:00:00Z");

        let mut inferred = Message::new(
            "m5".into(),
            "assistant",
            t1,
            vec![Part::text("inferred text".into(), t1)],
        );
        inferred.inferred_time = true;

        let data = session(vec![
            Message::new(
                "m1".into(),
                "system",
                t1,
                vec![Part::text("system prompt".into(), t1)],
            ),
            Message::new(
                "m2".into(),
                "user",
                t1,
                vec![
                    Part::text("hello!".into(), t1),
                    Part::text("implement bundle".into(), t1),
                    Part::text("undated segment".into(), 0),
                ],
            ),
            Message::new(
                "m3".into(),
                "assistant",
                t1,
                vec![
                    Part::Reasoning(TextPart {
                        text: "private reasoning".into(),
                        time_created: t1,
                    }),
                    Part::tool("bash", "c1", json!({"output": "ls"}), t1),
                ],
            ),
            Message::new(
                "m4".into(),
                "assistant",
                t1,
                vec![
                    Part::text("day 1 reply".into(), t1),
                    Part::text("day 1 reply".into(), t1),
                    Part::text("day 2 follow-up".into(), t2),
                    Part::text("out of range".into(), t3),
                ],
            ),
            inferred,
        ]);

        let sliced = extract_bundle(&data, &(d1..=d2));
        assert_eq!(sliced.keys().copied().collect::<Vec<_>>(), vec![d1, d2]);
        assert_eq!(
            sliced[&d1],
            vec![
                BundleMessage {
                    position: 2,
                    role: "user".into(),
                    text: "implement bundle".into(),
                },
                BundleMessage {
                    position: 4,
                    role: "assistant".into(),
                    text: "day 1 reply".into(),
                },
            ]
        );
        assert_eq!(
            sliced[&d2],
            vec![BundleMessage {
                position: 4,
                role: "assistant".into(),
                text: "day 2 follow-up".into(),
            }]
        );
    }
}
