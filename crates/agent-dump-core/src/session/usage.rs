use crate::session::{Message, SessionData, Stats};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Number, Value};
use std::collections::BTreeMap;

pub const UNKNOWN_MODEL: &str = "unknown";

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct UsageTotals {
    #[serde(default)]
    pub messages: usize,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub total_tokens: u64,
    pub recorded_cost_usd: Option<f64>,
}

impl UsageTotals {
    pub const fn has_recorded_cost(&self) -> bool {
        self.recorded_cost_usd.is_some()
    }

    pub const fn has_any_tokens(&self) -> bool {
        self.input_tokens > 0
            || self.output_tokens > 0
            || self.cache_read_tokens > 0
            || self.cache_write_tokens > 0
            || self.total_tokens > 0
    }

    pub fn add_assign(&mut self, other: &Self) {
        self.messages = self.messages.saturating_add(other.messages);
        self.input_tokens =
            self.input_tokens.saturating_add(other.input_tokens);
        self.output_tokens =
            self.output_tokens.saturating_add(other.output_tokens);
        self.cache_read_tokens = self
            .cache_read_tokens
            .saturating_add(other.cache_read_tokens);
        self.cache_write_tokens = self
            .cache_write_tokens
            .saturating_add(other.cache_write_tokens);
        self.total_tokens =
            self.total_tokens.saturating_add(other.total_tokens);
        if let Some(cost) = other.recorded_cost_usd {
            *self.recorded_cost_usd.get_or_insert(0.0) += cost;
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SessionUsage {
    pub totals: UsageTotals,
    pub by_model: BTreeMap<String, UsageTotals>,
}

pub(crate) fn number_to_u64(number: &Number) -> u64 {
    if let Some(value) = number.as_u64() {
        return value;
    }
    if let Some(value) = number.as_i64() {
        return u64::try_from(value).unwrap_or(0);
    }
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "Non-negative finite floats are range-checked before saturating to u64"
    )]
    number
        .as_f64()
        .filter(|value| value.is_finite() && *value > 0.0)
        .map_or(0, |value| value.round() as u64)
}

pub(crate) fn value_to_u64(value: &Value) -> u64 {
    value.as_number().map_or(0, number_to_u64)
}

fn non_negative_cost(number: &Number) -> Option<f64> {
    number
        .as_f64()
        .filter(|value| value.is_finite() && *value >= 0.0)
}

fn ephemeral_cache_write(tokens: &Map<String, Value>) -> u64 {
    tokens
        .get("cache_creation")
        .and_then(Value::as_object)
        .map_or(0, |creation| {
            creation
                .get("ephemeral_5m_input_tokens")
                .map_or(0, value_to_u64)
                .saturating_add(
                    creation
                        .get("ephemeral_1h_input_tokens")
                        .map_or(0, value_to_u64),
                )
        })
}

fn tokens_cache_tokens(tokens: &Map<String, Value>) -> (u64, u64) {
    let cache_obj = tokens.get("cache").and_then(Value::as_object);
    let read = cache_obj
        .and_then(|cache| cache.get("read"))
        .filter(|value| !value.is_null())
        .or_else(|| {
            tokens
                .get("cache_read_input_tokens")
                .filter(|value| !value.is_null())
        })
        .or_else(|| {
            tokens
                .get("cached_input_tokens")
                .filter(|value| !value.is_null())
        })
        .or_else(|| {
            tokens
                .get("cache_read_tokens")
                .filter(|value| !value.is_null())
        })
        .or_else(|| tokens.get("cacheRead").filter(|value| !value.is_null()))
        .map_or(0, value_to_u64);
    let write = cache_obj
        .and_then(|cache| cache.get("write"))
        .filter(|value| !value.is_null())
        .or_else(|| {
            tokens
                .get("cache_creation_input_tokens")
                .filter(|value| value.is_number())
        })
        .or_else(|| {
            tokens
                .get("cache_write_input_tokens")
                .filter(|value| !value.is_null())
        })
        .or_else(|| {
            tokens
                .get("cache_write_tokens")
                .filter(|value| !value.is_null())
        })
        .or_else(|| tokens.get("cacheWrite").filter(|value| !value.is_null()))
        .map_or_else(|| ephemeral_cache_write(tokens), value_to_u64);
    (read, write)
}

fn message_cache_tokens(message: &Message) -> (u64, u64) {
    tokens_cache_tokens(&message.tokens)
}

fn advisor_iterations(
    tokens: &Map<String, Value>,
) -> impl Iterator<Item = &Map<String, Value>> {
    tokens
        .get("iterations")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_object)
        .filter(|obj| {
            obj.get("type").and_then(Value::as_str) == Some("advisor_message")
        })
}

fn advisor_iteration_usage(iteration: &Map<String, Value>) -> UsageTotals {
    let (cache_read, cache_write) = tokens_cache_tokens(iteration);
    let input = iteration
        .get("input_tokens")
        .map_or(0, value_to_u64)
        .saturating_add(cache_read)
        .saturating_add(cache_write);
    let output = iteration.get("output_tokens").map_or(0, value_to_u64);
    let total = input.saturating_add(output);
    UsageTotals {
        messages: 1,
        input_tokens: input,
        output_tokens: output,
        cache_read_tokens: cache_read,
        cache_write_tokens: cache_write,
        total_tokens: total,
        recorded_cost_usd: None,
    }
}

fn message_usage(message: &Message, session_has_cost: bool) -> UsageTotals {
    let tokens = &message.tokens;
    let (cache_read, cache_write) = message_cache_tokens(message);
    let input = if let Some(raw_input) = tokens.get("input_tokens") {
        // Claude / Qoder format stores base input and cache tokens separately;
        // Stats::total_input_tokens sums all three.
        value_to_u64(raw_input)
            .saturating_add(cache_read)
            .saturating_add(cache_write)
    } else if let Some(raw_input) = tokens.get("input") {
        value_to_u64(raw_input)
    } else if tokens.contains_key("cache_read_input_tokens")
        || tokens.contains_key("cache_creation_input_tokens")
        || tokens.contains_key("cache_creation")
    {
        cache_read.saturating_add(cache_write)
    } else {
        0
    };
    let output_base = tokens
        .get("output_tokens")
        .or_else(|| tokens.get("output"))
        .map_or(0, value_to_u64);
    let reasoning = tokens.get("reasoning").map_or(0, value_to_u64);
    let output = output_base.saturating_add(reasoning);
    let explicit_total = tokens.get("total").map_or(0, value_to_u64);
    let total = if explicit_total > 0 {
        explicit_total
    } else {
        input.saturating_add(output)
    };
    // Unpriced messages leave Message::cost at integer 0; recorded costs
    // (including explicit $0.00) are stored as floats.
    let cost = non_negative_cost(&message.cost).and_then(|value| {
        if value > 0.0
            || (message.cost.is_f64()
                && session_has_cost
                && (total > 0 || input > 0 || output > 0))
        {
            Some(value)
        } else {
            None
        }
    });
    UsageTotals {
        messages: 1,
        input_tokens: input,
        output_tokens: output,
        cache_read_tokens: cache_read,
        cache_write_tokens: cache_write,
        total_tokens: total,
        recorded_cost_usd: cost,
    }
}

fn normalized_model_name(raw: Option<&str>, fallback: &str) -> String {
    if let Some(model) = raw.map(str::trim).filter(|m| !m.is_empty()) {
        return model.to_owned();
    }
    let fallback = fallback.trim();
    if !fallback.is_empty() {
        return fallback.to_owned();
    }
    UNKNOWN_MODEL.to_owned()
}

fn message_model_str(message: &Message) -> Option<&str> {
    message.model.as_ref().and_then(Value::as_str)
}

fn normalize_session_totals(
    stats: &Stats,
    messages: &[Message],
) -> UsageTotals {
    let input_tokens = stats.input_tokens();
    let output_tokens = stats.output_tokens();
    let mut cache_read_tokens = stats.cache_read_tokens();
    let mut cache_write_tokens = stats.cache_write_tokens();
    if cache_read_tokens == 0 || cache_write_tokens == 0 {
        let mut msg_read = 0_u64;
        let mut msg_write = 0_u64;
        for message in messages {
            let (read, write) = message_cache_tokens(message);
            msg_read = msg_read.saturating_add(read);
            msg_write = msg_write.saturating_add(write);
            for advisor in advisor_iterations(&message.tokens) {
                let (a_read, a_write) = tokens_cache_tokens(advisor);
                msg_read = msg_read.saturating_add(a_read);
                msg_write = msg_write.saturating_add(a_write);
            }
        }
        if cache_read_tokens == 0 {
            cache_read_tokens = msg_read;
        }
        if cache_write_tokens == 0 {
            cache_write_tokens = msg_write;
        }
    }
    let total_tokens = stats.resolved_total_tokens();
    let recorded_cost_usd = stats.recorded_cost_usd();
    UsageTotals {
        messages: if stats.message_count > 0 {
            stats.message_count
        } else {
            messages.len()
        },
        input_tokens,
        output_tokens,
        cache_read_tokens,
        cache_write_tokens,
        total_tokens,
        recorded_cost_usd,
    }
}

impl SessionUsage {
    pub fn from_session_data(data: &SessionData, fallback_model: &str) -> Self {
        let totals = normalize_session_totals(&data.stats, &data.messages);
        if !data.stats.by_model_usage.is_empty() {
            return Self {
                totals,
                by_model: data.stats.by_model_usage.clone(),
            };
        }
        let session_has_cost = totals.has_recorded_cost();
        let mut by_model: BTreeMap<String, UsageTotals> = BTreeMap::new();
        let mut any_message_usage = false;
        for message in &data.messages {
            let usage = message_usage(message, session_has_cost);
            if usage.has_any_tokens() || usage.has_recorded_cost() {
                any_message_usage = true;
                let model = normalized_model_name(
                    message_model_str(message),
                    fallback_model,
                );
                by_model.entry(model).or_default().add_assign(&usage);
            }
            for advisor in advisor_iterations(&message.tokens) {
                let advisor_usage = advisor_iteration_usage(advisor);
                if !advisor_usage.has_any_tokens() {
                    continue;
                }
                any_message_usage = true;
                let advisor_model = advisor
                    .get("model")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|model| {
                        !model.is_empty() && *model != "<synthetic>"
                    });
                let model =
                    normalized_model_name(advisor_model, fallback_model);
                by_model
                    .entry(model)
                    .or_default()
                    .add_assign(&advisor_usage);
            }
        }

        if !any_message_usage {
            let fallback = normalized_model_name(None, fallback_model);
            by_model.insert(fallback, totals.clone());
        } else if by_model.len() == 1 {
            // Reconcile single-model sessions with session-level totals so
            // pruned turns, descendant usage, or row-level totals match exactly.
            if let Some((_, entry)) = by_model.iter_mut().next() {
                *entry = totals.clone();
            }
        }

        Self { totals, by_model }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::Session;
    use crate::session::timestamp::Timestamp;
    use serde_json::json;
    use std::path::PathBuf;

    fn dummy_session(model: &str) -> Session {
        let ts = "2026-01-15T12:00:00Z".parse::<Timestamp>().unwrap();
        let mut session = Session::new(
            "s1".into(),
            "Demo".into(),
            PathBuf::from("/tmp/s1.jsonl"),
            ts,
            ts,
        );
        session.model = model.into();
        session
    }

    #[test]
    fn normalizes_unpriced_session_without_message_tokens_to_fallback_model() {
        let session = dummy_session("gpt-5-codex");
        let mut stats = Stats {
            total_input_tokens: 1200.into(),
            total_output_tokens: 300.into(),
            message_count: 2,
            ..Stats::default()
        };
        stats
            .extra
            .insert("total_cache_read_tokens".into(), json!(400));
        let data = session.payload(Vec::new(), stats);

        let usage = SessionUsage::from_session_data(&data, &session.model);
        assert_eq!(usage.totals.input_tokens, 1200);
        assert_eq!(usage.totals.output_tokens, 300);
        assert_eq!(usage.totals.cache_read_tokens, 400);
        assert_eq!(usage.totals.cache_write_tokens, 0);
        assert_eq!(usage.totals.total_tokens, 1500);
        assert_eq!(usage.totals.recorded_cost_usd, None);
        assert_eq!(usage.by_model.len(), 1);
        assert_eq!(usage.by_model["gpt-5-codex"], usage.totals);
    }

    #[test]
    fn attributes_multi_model_session_per_message() {
        let session = dummy_session("claude-sonnet-4");
        let mut m1 = Message::new("m1".into(), "assistant", 1_000, Vec::new());
        m1.model = Some(json!("claude-sonnet-4"));
        m1.tokens = json!({
            "input_tokens": 100,
            "output_tokens": 50,
            "cache_read_input_tokens": 200,
            "cache_creation_input_tokens": 40
        })
        .as_object()
        .unwrap()
        .clone();

        let mut m2 = Message::new("m2".into(), "assistant", 2_000, Vec::new());
        m2.model = Some(json!("claude-haiku-4"));
        m2.tokens = json!({
            "input_tokens": 20,
            "output_tokens": 10,
            "cache_read_input_tokens": 30,
            "cache_creation_input_tokens": 5
        })
        .as_object()
        .unwrap()
        .clone();

        let stats = Stats {
            total_input_tokens: (100 + 200 + 40 + 20 + 30 + 5).into(),
            total_output_tokens: 60.into(),
            message_count: 2,
            ..Stats::default()
        };
        let data = session.payload(vec![m1, m2], stats);
        let usage = SessionUsage::from_session_data(&data, &session.model);

        assert_eq!(usage.totals.input_tokens, 395);
        assert_eq!(usage.totals.output_tokens, 60);
        assert_eq!(usage.totals.cache_read_tokens, 230);
        assert_eq!(usage.totals.cache_write_tokens, 45);
        assert_eq!(usage.totals.total_tokens, 455);
        assert_eq!(usage.totals.recorded_cost_usd, None);

        assert_eq!(usage.by_model.len(), 2);
        let sonnet = &usage.by_model["claude-sonnet-4"];
        assert_eq!(sonnet.input_tokens, 340);
        assert_eq!(sonnet.output_tokens, 50);
        assert_eq!(sonnet.cache_read_tokens, 200);
        assert_eq!(sonnet.cache_write_tokens, 40);
        assert_eq!(sonnet.total_tokens, 390);
        assert_eq!(sonnet.recorded_cost_usd, None);

        let haiku = &usage.by_model["claude-haiku-4"];
        assert_eq!(haiku.input_tokens, 55);
        assert_eq!(haiku.output_tokens, 10);
        assert_eq!(haiku.cache_read_tokens, 30);
        assert_eq!(haiku.cache_write_tokens, 5);
        assert_eq!(haiku.total_tokens, 65);
        assert_eq!(haiku.recorded_cost_usd, None);
    }

    #[test]
    fn preserves_recorded_cost_for_priced_multi_model_session() {
        let session = dummy_session("gpt-4.1");
        let mut m1 = Message::new("m1".into(), "assistant", 1_000, Vec::new());
        m1.model = Some(json!("gpt-4.1"));
        m1.tokens = json!({
            "input": 500,
            "output": 100,
            "cache": {"read": 100, "write": 20}
        })
        .as_object()
        .unwrap()
        .clone();
        m1.cost = Number::from_f64(0.015).unwrap();

        let mut m2 = Message::new("m2".into(), "assistant", 2_000, Vec::new());
        m2.model = Some(json!("o4-mini"));
        m2.tokens = json!({
            "input": 300,
            "output": 50,
            "reasoning": 25,
            "cache": {"read": 50, "write": 0}
        })
        .as_object()
        .unwrap()
        .clone();
        m2.cost = Number::from_f64(0.005).unwrap();

        let stats = Stats {
            total_cost: Number::from_f64(0.02).unwrap(),
            total_input_tokens: 800.into(),
            total_output_tokens: 175.into(),
            total_tokens: Some(975.into()),
            total_cache_read_tokens: 150,
            total_cache_write_tokens: 20,
            has_recorded_cost: true,
            message_count: 2,
            ..Stats::default()
        };
        let data = session.payload(vec![m1, m2], stats);
        let usage = SessionUsage::from_session_data(&data, &session.model);

        assert_eq!(usage.totals.recorded_cost_usd, Some(0.02));
        assert_eq!(usage.by_model["gpt-4.1"].recorded_cost_usd, Some(0.015));
        assert_eq!(usage.by_model["o4-mini"].recorded_cost_usd, Some(0.005));
        assert_eq!(usage.by_model["o4-mini"].output_tokens, 75);
    }

    #[test]
    fn falls_back_to_unknown_model_when_absent() {
        let session = dummy_session("");
        let stats = Stats {
            total_input_tokens: 10.into(),
            total_output_tokens: 5.into(),
            ..Stats::default()
        };
        let data = session.payload(Vec::new(), stats);
        let usage = SessionUsage::from_session_data(&data, &session.model);
        assert!(usage.by_model.contains_key(UNKNOWN_MODEL));
    }

    #[test]
    fn keeps_unpriced_model_none_in_mixed_priced_session() {
        let session = dummy_session("model-billed");
        let mut billed =
            Message::new("m1".into(), "assistant", 1_000, Vec::new());
        billed.model = Some(json!("model-billed"));
        billed.tokens = json!({"input": 100, "output": 50})
            .as_object()
            .unwrap()
            .clone();
        billed.cost = Number::from_f64(0.015).unwrap();

        let mut free =
            Message::new("m2".into(), "assistant", 2_000, Vec::new());
        free.model = Some(json!("model-free"));
        free.tokens = json!({"input": 80, "output": 20})
            .as_object()
            .unwrap()
            .clone();
        free.cost = Number::from_f64(0.0).unwrap();

        let mut unpriced =
            Message::new("m3".into(), "assistant", 3_000, Vec::new());
        unpriced.model = Some(json!("model-unpriced"));
        unpriced.tokens = json!({"input": 200, "output": 40})
            .as_object()
            .unwrap()
            .clone();

        let stats = Stats {
            total_cost: Number::from_f64(0.015).unwrap(),
            total_input_tokens: 380.into(),
            total_output_tokens: 110.into(),
            total_tokens: Some(490.into()),
            has_recorded_cost: true,
            message_count: 3,
            ..Stats::default()
        };
        let data = session.payload(vec![billed, free, unpriced], stats);
        let usage = SessionUsage::from_session_data(&data, &session.model);

        assert_eq!(usage.totals.recorded_cost_usd, Some(0.015));
        assert_eq!(
            usage.by_model["model-billed"].recorded_cost_usd,
            Some(0.015)
        );
        assert_eq!(usage.by_model["model-free"].recorded_cost_usd, Some(0.0));
        assert_eq!(usage.by_model["model-unpriced"].recorded_cost_usd, None);
    }

    #[test]
    fn cache_creation_tiers_fallback_and_no_double_counting() {
        let session = dummy_session("claude-sonnet-4-6");
        let mut m1 = Message::new("m1".into(), "assistant", 1_000, Vec::new());
        m1.model = Some(json!("claude-sonnet-4-6"));
        m1.tokens = json!({
            "input_tokens": 100,
            "output_tokens": 20,
            "cache_creation": {
                "ephemeral_5m_input_tokens": 30,
                "ephemeral_1h_input_tokens": 15
            }
        })
        .as_object()
        .unwrap()
        .clone();

        let mut m2 = Message::new("m2".into(), "assistant", 2_000, Vec::new());
        m2.model = Some(json!("claude-haiku-4-5"));
        m2.tokens = json!({
            "input_tokens": 50,
            "output_tokens": 10,
            "cache_creation_input_tokens": 40,
            "cache_creation": {
                "ephemeral_5m_input_tokens": 30,
                "ephemeral_1h_input_tokens": 10
            }
        })
        .as_object()
        .unwrap()
        .clone();

        let stats = Stats {
            total_input_tokens: (100 + 45 + 50 + 40).into(),
            total_output_tokens: 30.into(),
            message_count: 2,
            ..Stats::default()
        };
        let data = session.payload(vec![m1, m2], stats);
        let usage = SessionUsage::from_session_data(&data, &session.model);

        assert_eq!(usage.totals.cache_write_tokens, 85);
        assert_eq!(usage.by_model["claude-sonnet-4-6"].cache_write_tokens, 45);
        assert_eq!(usage.by_model["claude-sonnet-4-6"].input_tokens, 145);
        assert_eq!(usage.by_model["claude-haiku-4-5"].cache_write_tokens, 40);
        assert_eq!(usage.by_model["claude-haiku-4-5"].input_tokens, 90);
    }

    #[test]
    fn advisor_iterations_split_models_and_ignore_message_iterations() {
        let session = dummy_session("claude-sonnet-4-6");
        let mut m1 = Message::new("m1".into(), "assistant", 1_000, Vec::new());
        m1.model = Some(json!("claude-sonnet-4-6"));
        m1.tokens = json!({
            "input_tokens": 100,
            "output_tokens": 40,
            "cache_read_input_tokens": 200,
            "cache_creation": {
                "ephemeral_5m_input_tokens": 30,
                "ephemeral_1h_input_tokens": 20
            },
            "iterations": [
                {
                    "type": "message",
                    "input_tokens": 100,
                    "output_tokens": 40,
                    "cache_read_input_tokens": 200,
                    "cache_creation_input_tokens": 50
                },
                {
                    "type": "advisor_message",
                    "model": "claude-opus-4-6",
                    "input_tokens": 500,
                    "output_tokens": 80,
                    "cache_read_input_tokens": 1000,
                    "cache_creation_input_tokens": 60
                }
            ]
        })
        .as_object()
        .unwrap()
        .clone();

        let stats = Stats {
            total_input_tokens: (350 + 1560).into(),
            total_output_tokens: 120.into(),
            total_cache_read_tokens: 1200,
            total_cache_write_tokens: 110,
            message_count: 1,
            ..Stats::default()
        };
        let data = session.payload(vec![m1], stats);
        let usage = SessionUsage::from_session_data(&data, &session.model);

        assert_eq!(usage.by_model.len(), 2);
        let sonnet = &usage.by_model["claude-sonnet-4-6"];
        assert_eq!(sonnet.input_tokens, 350);
        assert_eq!(sonnet.output_tokens, 40);
        assert_eq!(sonnet.cache_read_tokens, 200);
        assert_eq!(sonnet.cache_write_tokens, 50);
        assert_eq!(sonnet.total_tokens, 390);

        let opus = &usage.by_model["claude-opus-4-6"];
        assert_eq!(opus.input_tokens, 1560);
        assert_eq!(opus.output_tokens, 80);
        assert_eq!(opus.cache_read_tokens, 1000);
        assert_eq!(opus.cache_write_tokens, 60);
        assert_eq!(opus.total_tokens, 1640);

        // Same-model advisor + main message reconciles cleanly in single-model branch.
        let mut same_msg =
            Message::new("m2".into(), "assistant", 2_000, Vec::new());
        same_msg.model = Some(json!("claude-sonnet-4-6"));
        same_msg.tokens = json!({
            "input_tokens": 100,
            "output_tokens": 20,
            "iterations": [{
                "type": "advisor_message",
                "model": "claude-sonnet-4-6",
                "input_tokens": 50,
                "output_tokens": 10
            }]
        })
        .as_object()
        .unwrap()
        .clone();
        let same_stats = Stats {
            total_input_tokens: 150.into(),
            total_output_tokens: 30.into(),
            message_count: 2,
            ..Stats::default()
        };
        let same_data = session.payload(vec![same_msg], same_stats);
        let same_usage =
            SessionUsage::from_session_data(&same_data, &session.model);
        assert_eq!(same_usage.by_model.len(), 1);
        assert_eq!(same_usage.by_model["claude-sonnet-4-6"], same_usage.totals);

        // Zero top-level tokens with advisor-only tokens attributes strictly to advisor model.
        let mut advisor_only =
            Message::new("m3".into(), "assistant", 3_000, Vec::new());
        advisor_only.model = Some(json!("claude-sonnet-4-6"));
        advisor_only.tokens = json!({
            "input_tokens": 0,
            "output_tokens": 0,
            "iterations": [{
                "type": "advisor_message",
                "model": "claude-opus-4-6",
                "input_tokens": 75,
                "output_tokens": 25
            }]
        })
        .as_object()
        .unwrap()
        .clone();
        let advisor_stats = Stats {
            total_input_tokens: 75.into(),
            total_output_tokens: 25.into(),
            message_count: 1,
            ..Stats::default()
        };
        let advisor_data = session.payload(vec![advisor_only], advisor_stats);
        let advisor_usage =
            SessionUsage::from_session_data(&advisor_data, &session.model);
        assert_eq!(advisor_usage.by_model.len(), 1);
        assert_eq!(
            advisor_usage.by_model["claude-opus-4-6"],
            advisor_usage.totals
        );
    }
}
