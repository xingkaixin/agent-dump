use crate::query::{Query, text::TextQuery, transcript::searchable_message};
use crate::session::SessionData;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::fmt::Write;
use std::ops::Range;

#[derive(Serialize)]
pub struct Location {
    pub position: usize,
    pub locator: String,
    pub role: String,
    pub snippet: String,
}

struct HashWriter {
    hasher: Sha256,
    bytes: usize,
}

impl std::io::Write for HashWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.hasher.update(bytes);
        self.bytes = self.bytes.saturating_add(bytes.len());
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn finalize_hex(hasher: Sha256) -> crate::Result<String> {
    let mut hash = String::with_capacity(64);
    for byte in hasher.finalize() {
        write!(hash, "{byte:02x}")?;
    }
    Ok(hash)
}

pub fn revision(data: &SessionData) -> crate::Result<String> {
    Ok(revision_and_bytes(data)?.0)
}

pub fn revision_and_bytes(
    data: &SessionData,
) -> crate::Result<(String, usize)> {
    let mut writer = std::io::BufWriter::with_capacity(
        64 * 1024,
        HashWriter {
            hasher: Sha256::new(),
            bytes: 0,
        },
    );
    serde_json::to_writer(&mut writer, &(&data.id, &data.messages))?;
    let inner = writer
        .into_inner()
        .map_err(std::io::IntoInnerError::into_error)?;
    Ok((finalize_hex(inner.hasher)?, inner.bytes))
}

/// Computes the exact same SHA-256 revision as `revision(data)` while
/// streaming each serialized `Message` JSON payload to `visit` in one pass.
pub fn revision_with_message_json(
    data: &SessionData,
    mut visit: impl FnMut(&[u8]) -> crate::Result<()>,
) -> crate::Result<(String, usize)> {
    let mut hasher = Sha256::new();
    let mut total_bytes = 0usize;
    let mut feed = |bytes: &[u8]| {
        hasher.update(bytes);
        total_bytes = total_bytes.saturating_add(bytes.len());
    };
    let mut buf = Vec::with_capacity(4096);
    feed(b"[");
    serde_json::to_writer(&mut buf, &data.id)?;
    feed(&buf);
    feed(b",[");
    for (index, message) in data.messages.iter().enumerate() {
        if index > 0 {
            feed(b",");
        }
        buf.clear();
        serde_json::to_writer(&mut buf, message)?;
        feed(&buf);
        visit(&buf)?;
    }
    feed(b"]]");
    Ok((finalize_hex(hasher)?, total_bytes))
}

pub fn locate(
    data: &SessionData,
    query: &Query,
) -> crate::Result<Vec<Location>> {
    let revision = revision(data)?;
    Ok(locate_with_revision(data, &revision, query))
}

pub fn locate_with_revision(
    data: &SessionData,
    revision: &str,
    query: &Query,
) -> Vec<Location> {
    evidence(data, query)
        .into_iter()
        .map(|(index, snippet)| {
            let position = index + 1;
            Location {
                position,
                locator: format!("{revision}:{position}"),
                role: data.messages[index].role.clone(),
                snippet,
            }
        })
        .collect()
}

pub fn hits(data: &SessionData, query: &Query) -> Vec<usize> {
    evidence(data, query)
        .into_iter()
        .map(|(index, _)| index)
        .collect()
}

fn evidence(data: &SessionData, query: &Query) -> Vec<(usize, String)> {
    let text = TextQuery::new(
        query.keyword.as_deref().unwrap_or(""),
        crate::query::text::Mode::Terms,
    );
    if text.literals.is_empty() {
        return Vec::new();
    }
    let terms: Vec<_> = text
        .literals
        .iter()
        .map(|term| TextQuery::new(term, crate::query::text::Mode::Phrase))
        .collect();
    data.messages
        .iter()
        .enumerate()
        .filter_map(|(index, message)| {
            if query
                .roles
                .as_ref()
                .is_some_and(|roles| !roles.contains(&message.role))
            {
                return None;
            }
            let content = searchable_message(message);
            let evidence =
                terms.iter().find_map(|term| term.find(&[&content]))?;
            Some((index, evidence.snippet))
        })
        .collect()
}

pub fn window(
    data: &SessionData,
    locator: &str,
    before: usize,
    after: usize,
    zh: bool,
) -> crate::Result<Range<usize>> {
    if !locator.contains(':') {
        return Err(
            crate::output::i18n::t("MESSAGE_LOCATOR_INVALID", zh, &[]).into()
        );
    }
    let revision = revision(data)?;
    window_with_revision(data, &revision, locator, before, after, zh)
}

pub fn window_with_revision(
    data: &SessionData,
    revision: &str,
    locator: &str,
    before: usize,
    after: usize,
    zh: bool,
) -> crate::Result<Range<usize>> {
    window_with_revision_len(
        data.messages.len(),
        revision,
        locator,
        before,
        after,
        zh,
    )
}

pub fn window_with_revision_len(
    total_messages: usize,
    revision: &str,
    locator: &str,
    before: usize,
    after: usize,
    zh: bool,
) -> crate::Result<Range<usize>> {
    let Some((expected, position)) = locator.split_once(':') else {
        return Err(
            crate::output::i18n::t("MESSAGE_LOCATOR_INVALID", zh, &[]).into()
        );
    };
    let position = position
        .parse::<usize>()
        .ok()
        .filter(|p| *p > 0 && *p <= total_messages);
    if expected != revision || position.is_none() {
        return Err(
            crate::output::i18n::t("MESSAGE_LOCATOR_STALE", zh, &[]).into()
        );
    }
    let index = position.unwrap() - 1;
    Ok(index.saturating_sub(before)
        ..index
            .saturating_add(after)
            .saturating_add(1)
            .min(total_messages))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::{Message, Part, Stats};

    fn sample_data() -> SessionData {
        let messages = vec![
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
            Message::new(
                "m3".into(),
                "user",
                3,
                vec![Part::text("third".into(), 3)],
            ),
        ];
        SessionData {
            extra: serde_json::Map::default(),
            id: "s1".into(),
            title: "t".into(),
            slug: serde_json::Value::Null,
            directory: serde_json::Value::Null,
            version: serde_json::Value::Null,
            time_created: 1,
            time_updated: 3,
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
    fn window_with_revision_matches_window_and_rejects_stale_or_invalid() {
        let data = sample_data();
        let rev = revision(&data).unwrap();
        let locator = format!("{rev}:2");

        assert_eq!(
            window_with_revision(&data, &rev, &locator, 1, 1, false).unwrap(),
            window(&data, &locator, 1, 1, false).unwrap()
        );
        assert_eq!(
            window_with_revision(&data, "wrong-rev", &locator, 1, 1, false)
                .unwrap_err()
                .to_string(),
            crate::output::i18n::t("MESSAGE_LOCATOR_STALE", false, &[])
        );
        assert_eq!(
            window_with_revision(&data, &rev, "bad-locator", 1, 1, false)
                .unwrap_err()
                .to_string(),
            crate::output::i18n::t("MESSAGE_LOCATOR_INVALID", false, &[])
        );
    }

    #[test]
    fn revision_streaming_variants_match_exact_sha256_and_bytes() {
        let data = sample_data();
        let (rev, bytes) = revision_and_bytes(&data).unwrap();
        let expected_json =
            serde_json::to_vec(&(&data.id, &data.messages)).unwrap();
        assert_eq!(bytes, expected_json.len());

        let mut captured = Vec::new();
        let (stream_rev, stream_bytes) =
            revision_with_message_json(&data, |msg_bytes| {
                captured.push(msg_bytes.to_vec());
                Ok(())
            })
            .unwrap();
        assert_eq!(stream_rev, rev);
        assert_eq!(stream_bytes, bytes);
        assert_eq!(captured.len(), data.messages.len());
        for (idx, raw) in captured.iter().enumerate() {
            assert_eq!(
                raw.as_slice(),
                serde_json::to_vec(&data.messages[idx]).unwrap().as_slice()
            );
        }

        let empty = SessionData {
            messages: Vec::new(),
            ..data
        };
        let (empty_rev, empty_bytes) = revision_and_bytes(&empty).unwrap();
        let (empty_stream_rev, empty_stream_bytes) =
            revision_with_message_json(&empty, |_| Ok(())).unwrap();
        assert_eq!(empty_stream_rev, empty_rev);
        assert_eq!(empty_stream_bytes, empty_bytes);
    }
}
