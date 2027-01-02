use crate::compat::value::{
    integer, objects, parse_json, string, text, truthy,
};
use crate::providers::contract::{MessageUsageSample, build_session_usage};
use crate::providers::desktop::{Cutoff, Kind, timestamp};
use crate::providers::error::ProviderError;
use crate::providers::serde_stream::{KeySeed, OptStrSeed};
use crate::providers::sqlite::connection::{
    Hasher64, has_leading_index, has_table, rows,
};
use crate::session::usage::{SessionUsage, UsageTotals};
use crate::session::{Message, Part, Session, SessionData, Stats, TextPart};
use rusqlite::{Connection, ToSql, types::ValueRef};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

const DATABASE: &str = "v2/sqlite/runtime-state.sqlite";
const MESSAGES: &str = "SELECT msg_id, role, turn_id, source, created_at_ms, data_json FROM \
    local_runtime_message_rows WHERE session_id = ? ORDER BY id";

pub fn search_roots() -> crate::Result<Vec<(&'static str, PathBuf)>> {
    for (variable, label) in [
        (
            "MINIMAX_DATA_DIR",
            "MINIMAX_DATA_DIR/v2/sqlite/runtime-state.sqlite",
        ),
        (
            "MAVIS_DATA_DIR",
            "MAVIS_DATA_DIR/v2/sqlite/runtime-state.sqlite",
        ),
    ] {
        if let Some(root) = crate::providers::files::environment_path(variable)?
        {
            return Ok(vec![(label, root.join(DATABASE))]);
        }
    }
    let home = crate::providers::files::environment_root("HOME", "")?;
    let primary = home.join(".minimax").join(DATABASE);
    let legacy = home.join(".minimax-code").join(DATABASE);
    Ok(vec![if !primary.exists() && legacy.exists() {
        (
            "MiniMax Code ~/.minimax-code/v2/sqlite/runtime-state.sqlite",
            legacy,
        )
    } else {
        (
            "MiniMax Code ~/.minimax/v2/sqlite/runtime-state.sqlite",
            primary,
        )
    }])
}

fn validate(connection: &Connection, path: &Path) -> crate::Result<()> {
    for (table, required) in [
        (
            "local_runtime_sessions",
            "session_id columnar_version runtime visibility session_kind \
            archived title workspace_dir parent_session_id created_at_ms \
            updated_at_ms extra_data_json",
        ),
        (
            "local_runtime_message_rows",
            "id session_id msg_id role turn_id source created_at_ms data_json",
        ),
        ("local_runtime_messages", "session_id display_messages_json"),
        ("local_runtime_message_row_migrations", "session_id"),
    ] {
        let columns =
            rows(connection, &format!("PRAGMA table_info({table})"), &[])?;
        if required
            .split_whitespace()
            .any(|name| !columns.iter().any(|column| column["name"] == name))
        {
            return Err(ProviderError::capability(
                [
                    "This database does not contain the supported MiniMax \
                    Code session tables and columns.",
                    "数据库不包含受支持的 MiniMax Code 会话表和字段。",
                ],
                [
                    "Use the current CLI v2/sqlite/runtime-state.sqlite \
                    database. Legacy history recovery and desktop data are \
                    not supported.",
                    "请使用当前 CLI 的 v2/sqlite/runtime-state.sqlite \
                    数据库，暂不支持旧版历史恢复和桌面端数据。",
                ],
                vec![crate::storage::source_io::path_text(path), table.into()],
            )
            .into());
        }
    }
    Ok(())
}

pub fn sessions(
    connection: &Connection,
    path: &Path,
    id: Option<&str>,
    cutoff: Option<Cutoff>,
) -> crate::Result<crate::providers::contract::Discovery> {
    validate(connection, path)?;
    let has_usage = has_table(connection, "local_runtime_token_usage")?;

    let effective_cutoff = match (id, cutoff) {
        (None, Some(Cutoff::Created(val))) => {
            let any_older: bool = connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM local_runtime_sessions \
                 WHERE COALESCE(created_at_ms, updated_at_ms) IS NULL \
                 OR COALESCE(created_at_ms, updated_at_ms) < ?1)",
                [val],
                |r| r.get(0),
            )?;
            any_older.then_some(Cutoff::Created(val))
        }
        (None, Some(Cutoff::Updated(val))) => {
            let any_older: bool = connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM local_runtime_sessions \
                 WHERE updated_at_ms IS NULL OR updated_at_ms < ?1)",
                [val],
                |r| r.get(0),
            )?;
            any_older.then_some(Cutoff::Updated(val))
        }
        _ => cutoff,
    };

    let mut ctes = Vec::new();
    let mut params: Vec<&dyn ToSql> = Vec::new();
    let cutoff_value = match effective_cutoff {
        None => None,
        Some(Cutoff::Created(v) | Cutoff::Updated(v)) => Some(v),
    };
    let (msg_filter, use_filter, mig_filter, outer_where) =
        if let Some(session_id) = &id {
            params.push(session_id);
            (
                " WHERE session_id = ?1",
                " WHERE session_id = ?1",
                " AND l.session_id = ?1",
                " WHERE s.session_id = ?1",
            )
        } else if let Some(cutoff_mode) = effective_cutoff {
            if let Some(val) = &cutoff_value {
                params.push(val);
            }
            match cutoff_mode {
                Cutoff::Created(_) => {
                    ctes.push(
                        "target(session_id) AS MATERIALIZED (SELECT \
                        session_id FROM local_runtime_sessions WHERE \
                        COALESCE(created_at_ms, updated_at_ms) >= ?1)"
                            .to_owned(),
                    );
                }
                Cutoff::Updated(_) => {
                    let mut target_arms = vec![
                        "SELECT session_id FROM local_runtime_sessions WHERE \
                        updated_at_ms >= ?1",
                        "SELECT session_id FROM local_runtime_message_rows \
                        WHERE created_at_ms >= ?1",
                    ];
                    if has_usage {
                        target_arms.push(
                            "SELECT session_id FROM local_runtime_token_usage \
                            WHERE ts >= ?1",
                        );
                    }
                    ctes.push(format!(
                        "target(session_id) AS MATERIALIZED ({})",
                        target_arms.join(" UNION ")
                    ));
                }
            }
            (
                " WHERE session_id IN (SELECT session_id FROM target)",
                " WHERE session_id IN (SELECT session_id FROM target)",
                " AND l.session_id IN (SELECT session_id FROM target)",
                " WHERE s.session_id IN (SELECT session_id FROM target)",
            )
        } else {
            ("", "", "", "")
        };

    ctes.push(format!(
        "msg_agg AS (SELECT session_id, COUNT(*) AS message_count, \
        MAX(created_at_ms) AS message_activity, MAX(id) AS fp_msg_max_id, \
        SUM(COALESCE(octet_length(data_json), 0)) AS fp_msg_bytes, \
        MIN(COALESCE(substr(data_json, 1, 64), '')) AS fp_msg_min, \
        MAX(COALESCE(substr(data_json, 1, 64), '')) AS fp_msg_max \
        FROM local_runtime_message_rows{msg_filter} GROUP BY session_id)"
    ));
    let mut joins = String::from(
        "LEFT JOIN msg_agg m ON m.session_id = s.session_id \
         LEFT JOIN legacy_mig lm ON lm.session_id = s.session_id",
    );
    let (usage_cols, total_cols) = if has_usage {
        ctes.push(format!(
            "use_agg AS (SELECT session_id, COUNT(*) AS fp_use_cnt, \
            MAX(ts) AS usage_activity, \
            SUM(COALESCE(input_tokens, 0)) AS fp_use_in, \
            SUM(COALESCE(output_tokens, 0)) AS fp_use_out, \
            SUM(COALESCE(reasoning_tokens, 0)) AS fp_use_reas, \
            SUM(COALESCE(cache_read_tokens, 0)) AS fp_use_cr, \
            SUM(COALESCE(cache_write_tokens, 0)) AS fp_use_cw, \
            TOTAL(COALESCE(cost_usd, 0.0)) AS fp_use_cost, \
            MIN(COALESCE(model, '')) AS fp_use_mmin, \
            MAX(COALESCE(model, '')) AS fp_use_mmax \
            FROM local_runtime_token_usage{use_filter} GROUP BY session_id)"
        ));
        joins.push_str(" LEFT JOIN use_agg u ON u.session_id = s.session_id");
        (
            "u.usage_activity, u.fp_use_cnt, u.fp_use_in, u.fp_use_out, \
             u.fp_use_reas, u.fp_use_cr, u.fp_use_cw, u.fp_use_cost, \
             u.fp_use_mmin, u.fp_use_mmax",
            27usize,
        )
    } else {
        ("NULL AS usage_activity", 18usize)
    };
    ctes.push(format!(
        "legacy_mig AS (SELECT l.session_id FROM local_runtime_messages l \
        LEFT JOIN local_runtime_message_row_migrations r ON r.session_id = \
        l.session_id WHERE r.session_id IS NULL AND \
        trim(l.display_messages_json) <> '[]'{mig_filter})"
    ));

    let sql = format!(
        "WITH {} SELECT s.session_id, s.columnar_version, s.visibility, \
        s.session_kind, s.title, s.workspace_dir, s.parent_session_id, \
        s.created_at_ms, s.updated_at_ms, s.extra_data_json, \
        COALESCE(m.message_count, 0) AS message_count, m.message_activity, \
        (lm.session_id IS NOT NULL) AS legacy_pending, m.fp_msg_max_id, \
        m.fp_msg_bytes, m.fp_msg_min, m.fp_msg_max, {usage_cols} \
        FROM local_runtime_sessions s {joins}{outer_where} \
        ORDER BY COALESCE(s.created_at_ms, s.updated_at_ms) DESC, \
        s.session_id",
        ctes.join(", ")
    );
    let mut stmt = connection.prepare(&sql)?;
    let mut qrows = stmt.query(params.as_slice())?;
    let mut result =
        crate::providers::contract::Discovery::available(Vec::new());
    let mut untitled: Vec<usize> = Vec::new();
    while let Some(r) = qrows.next()? {
        let session_id = match r.get_ref(0)? {
            ValueRef::Text(b) => std::str::from_utf8(b)?.to_owned(),
            other => string(&value_ref_to_json(other)?),
        };
        match decode_discovered_session(path, r, &session_id, total_cols) {
            Ok(Some((session, needs_prompt))) => {
                if needs_prompt {
                    untitled.push(result.sessions.len());
                }
                result.sessions.push(session);
            }
            Ok(None) => (),
            Err(error) if id.is_none() => result.failures.push(
                crate::providers::contract::SessionFailure {
                    source: session_id,
                    error,
                },
            ),
            Err(error) => return Err(error),
        }
    }
    drop(qrows);
    drop(stmt);
    if !untitled.is_empty() {
        resolve_untitled_prompts(connection, &mut result.sessions, &untitled)?;
    }
    Ok(result)
}

fn value_ref_to_json(value: ValueRef<'_>) -> crate::Result<Value> {
    Ok(match value {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(n) => n.into(),
        ValueRef::Real(n) => crate::compat::json::float(n).into(),
        ValueRef::Text(b) => std::str::from_utf8(b)?.into(),
        ValueRef::Blob(b) => b.iter().copied().map(Value::from).collect(),
    })
}

fn decode_discovered_session(
    path: &Path,
    r: &rusqlite::Row<'_>,
    id: &str,
    total_cols: usize,
) -> crate::Result<Option<(Session, bool)>> {
    let visibility = match r.get_ref(2)? {
        ValueRef::Text(b) => std::str::from_utf8(b)?,
        _ => "",
    };
    let parent_empty = match r.get_ref(6)? {
        ValueRef::Text(b) => b.is_empty(),
        _ => true,
    };
    let kind = match r.get_ref(3)? {
        ValueRef::Text(b) => std::str::from_utf8(b)?,
        _ => "",
    };
    if (visibility == "hidden" && parent_empty)
        || matches!(kind, "peek" | "cron" | "channel")
    {
        return Ok(None);
    }
    let columnar_ok = matches!(r.get_ref(1)?, ValueRef::Integer(3));
    let legacy_pending = match r.get_ref(12)? {
        ValueRef::Integer(n) => n != 0,
        _ => false,
    };
    if !columnar_ok || legacy_pending {
        return Err(ProviderError::Message([
            "MiniMax Code session storage is unsupported or its display \
            migration is incomplete. Open the session in a compatible \
            MiniMax Code CLI to complete migration; agent-dump never \
            migrates source data.",
            "MiniMax Code 会话存储版本不受支持，或展示消息尚未完成迁移。\
            请使用兼容的 MiniMax Code CLI 打开会话完成迁移；\
            agent-dump 不会迁移源数据。",
        ])
        .into());
    }
    let msg_count_i64 = match r.get_ref(10)? {
        ValueRef::Integer(n) => n,
        _ => 0,
    };
    if msg_count_i64 == 0 {
        return Ok(None);
    }
    let extra_val = value_ref_to_json(r.get_ref(9)?)?;
    let extra = crate::providers::sqlite::connection::json_cell(&extra_val)?;
    if !extra.is_object() {
        return Err(ProviderError::invalid(format!(
            "Invalid MiniMax Code session metadata: {id}"
        ))
        .into());
    }
    let created_val = value_ref_to_json(r.get_ref(7)?)?;
    let updated_val = value_ref_to_json(r.get_ref(8)?)?;
    let msg_act_val = value_ref_to_json(r.get_ref(11)?)?;
    let use_act_val = value_ref_to_json(r.get_ref(17)?)?;
    let created_cell = if created_val.is_null() {
        &updated_val
    } else {
        &created_val
    };
    let created = timestamp(created_cell).ok_or_else(|| {
        format!("Invalid MiniMax Code session timestamp: {id}")
    })?;
    let updated = timestamp(&updated_val).ok_or_else(|| {
        format!("Invalid MiniMax Code session timestamp: {id}")
    })?;
    let updated = [&msg_act_val, &use_act_val]
        .into_iter()
        .filter_map(timestamp)
        .fold(updated, Ord::max);
    let directory = match r.get_ref(5)? {
        ValueRef::Text(b) => std::str::from_utf8(b)?,
        _ => "",
    };
    let raw_title = match r.get_ref(4)? {
        ValueRef::Text(b) => std::str::from_utf8(b)?,
        _ => "",
    };
    let explicit_title = title(raw_title);
    let needs_prompt = explicit_title.is_none();
    let fallback_title = explicit_title
        .or_else(|| crate::providers::title::basename(directory))
        .or_else(|| crate::providers::title::normalize_title(id))
        .unwrap_or_else(|| "Untitled Session".into());
    let mut h = Hasher64::default();
    for col in 0..total_cols {
        if col != 12 {
            h.write_value_ref(r.get_ref(col)?);
        }
    }
    let fp = format!("minimax:{:016x}", h.finish());
    let mut session = Session::new(
        id.to_owned(),
        fallback_title,
        path.to_owned(),
        created,
        updated,
    );
    session.directory = directory.into();
    session.model = text(&extra["effectiveModel"]).trim().into();
    session.message_count = usize::try_from(msg_count_i64).ok();
    session.source_metadata = json!({ "fingerprint": fp });
    Ok(Some((session, needs_prompt)))
}

fn title(value: &str) -> Option<String> {
    crate::providers::text::clean(value)
        .lines()
        .find_map(crate::providers::title::normalize_title)
}

const PROMPT_FILTER_SQL: &str = concat!(
    "(source IS NULL OR source NOT IN ",
    "('cron', 'thread-goal', 'team', 'background-task', 'system')) ",
    "AND (role = 'user' OR typeof(data_json) != 'text' ",
    r#"OR instr(data_json, '"user"') > 0 OR instr(data_json, '\u') > 0)"#,
);

fn prompt_from_message(message: &Message) -> Option<String> {
    if message.role != "user" || automated(message) {
        return None;
    }
    message.parts.iter().find_map(|part| match part {
        Part::Text(part) => title(&part.text),
        _ => None,
    })
}

fn prompt_from_messages(messages: &[Message]) -> Option<String> {
    messages.iter().find_map(prompt_from_message)
}

fn prompt_from_row(
    row: &rusqlite::Row<'_>,
    col_offset: usize,
) -> crate::Result<Option<String>> {
    let mut record = serde_json::Map::with_capacity(6);
    for (offset, name) in [
        "msg_id",
        "role",
        "turn_id",
        "source",
        "created_at_ms",
        "data_json",
    ]
    .into_iter()
    .enumerate()
    {
        record.insert(
            name.to_owned(),
            value_ref_to_json(row.get_ref(col_offset + offset)?)?,
        );
    }
    Ok(decode(&Value::Object(record))
        .ok()
        .and_then(|message| prompt_from_message(&message)))
}

fn resolve_untitled_prompts(
    connection: &Connection,
    sessions: &mut [Session],
    untitled: &[usize],
) -> crate::Result<()> {
    // Only user rows outside automated sources can supply a fallback title;
    // stopping on the first valid user prompt skips assistant/tool payloads.
    if untitled.len() == 1
        || has_leading_index(
            connection,
            "local_runtime_message_rows",
            "session_id",
        )?
    {
        let mut stmt = connection.prepare(&format!(
            "SELECT msg_id, role, turn_id, source, created_at_ms, data_json              FROM local_runtime_message_rows              WHERE session_id = ?1 AND {PROMPT_FILTER_SQL} ORDER BY id"
        ))?;
        for &idx in untitled {
            let mut qrows = stmt.query([sessions[idx].id.as_str()])?;
            while let Some(row) = qrows.next()? {
                if let Some(found) = prompt_from_row(row, 0)? {
                    sessions[idx].title = found;
                    break;
                }
            }
        }
        return Ok(());
    }

    let mut indices_by_id: HashMap<String, Vec<usize>> =
        HashMap::with_capacity(untitled.len());
    let mut unique_ids: Vec<String> = Vec::with_capacity(untitled.len());
    for &idx in untitled {
        let sid = &sessions[idx].id;
        if let Some(list) = indices_by_id.get_mut(sid) {
            list.push(idx);
        } else {
            unique_ids.push(sid.clone());
            indices_by_id.insert(sid.clone(), vec![idx]);
        }
    }
    let mut resolved: std::collections::HashSet<String> =
        std::collections::HashSet::new();
    for chunk in unique_ids.chunks(500) {
        let ph = vec!["?"; chunk.len()].join(", ");
        let params: Vec<&dyn ToSql> =
            chunk.iter().map(|id| id as &dyn ToSql).collect();
        let mut stmt = connection.prepare(&format!(
            "SELECT session_id, msg_id, role, turn_id, source, created_at_ms,              data_json FROM local_runtime_message_rows              WHERE session_id IN ({ph}) AND {PROMPT_FILTER_SQL}              ORDER BY session_id, id"
        ))?;
        let mut qrows = stmt.query(params.as_slice())?;
        while let Some(row) = qrows.next()? {
            let ValueRef::Text(bytes) = row.get_ref(0)? else {
                continue;
            };
            let sid = std::str::from_utf8(bytes)?;
            if resolved.contains(sid) {
                continue;
            }
            if let Some(found) = prompt_from_row(row, 1)? {
                if let Some(indices) = indices_by_id.get(sid) {
                    for &idx in indices {
                        sessions[idx].title.clone_from(&found);
                    }
                }
                resolved.insert(sid.to_owned());
            }
        }
    }
    Ok(())
}

fn automated(message: &Message) -> bool {
    let field = |name| message.extra.get(name).map_or("", text);
    !field("kind").is_empty()
        || matches!(
            field("source"),
            "cron" | "thread-goal" | "team" | "background-task" | "system"
        )
}

struct MiniMaxMsgRoleInfo {
    is_eligible_assistant: bool,
}

fn is_eligible_assistant_row(row_role: &str, bytes: &[u8]) -> Option<bool> {
    struct MsgTypeSeed;
    #[derive(Clone, Copy)]
    enum MsgType {
        MissingOrNull,
        Normal,
        System,
        Other,
    }
    impl<'de> serde::de::DeserializeSeed<'de> for MsgTypeSeed {
        type Value = MsgType;
        fn deserialize<D: serde::Deserializer<'de>>(
            self,
            deserializer: D,
        ) -> Result<MsgType, D::Error> {
            struct V;
            impl<'de> serde::de::Visitor<'de> for V {
                type Value = MsgType;
                fn expecting(
                    &self,
                    f: &mut std::fmt::Formatter<'_>,
                ) -> std::fmt::Result {
                    f.write_str("any JSON value")
                }
                fn visit_unit<E>(self) -> Result<MsgType, E> {
                    Ok(MsgType::MissingOrNull)
                }
                fn visit_none<E>(self) -> Result<MsgType, E> {
                    Ok(MsgType::MissingOrNull)
                }
                fn visit_i64<E>(self, v: i64) -> Result<MsgType, E> {
                    Ok(match v {
                        1 | 2 => MsgType::Normal,
                        3 => MsgType::System,
                        _ => MsgType::Other,
                    })
                }
                fn visit_u64<E>(self, v: u64) -> Result<MsgType, E> {
                    Ok(match v {
                        1 | 2 => MsgType::Normal,
                        3 => MsgType::System,
                        _ => MsgType::Other,
                    })
                }
                fn visit_f64<E>(self, _: f64) -> Result<MsgType, E> {
                    Ok(MsgType::Other)
                }
                fn visit_bool<E>(self, _: bool) -> Result<MsgType, E> {
                    Ok(MsgType::Other)
                }
                fn visit_str<E>(self, _: &str) -> Result<MsgType, E> {
                    Ok(MsgType::Other)
                }
                fn visit_seq<A: serde::de::SeqAccess<'de>>(
                    self,
                    mut seq: A,
                ) -> Result<MsgType, A::Error> {
                    while seq.next_element::<serde::de::IgnoredAny>()?.is_some()
                    {
                    }
                    Ok(MsgType::Other)
                }
                fn visit_map<A: serde::de::MapAccess<'de>>(
                    self,
                    mut map: A,
                ) -> Result<MsgType, A::Error> {
                    let mut raw_num: Option<String> = None;
                    let mut entries = 0usize;
                    while let Some(key) = map.next_key_seed(KeySeed)? {
                        entries += 1;
                        if entries == 1 && key == "$serde_json::private::Number"
                        {
                            raw_num = Some(
                                map.next_value_seed(KeySeed)?.into_owned(),
                            );
                        } else {
                            raw_num = None;
                            map.next_value::<serde::de::IgnoredAny>()?;
                        }
                    }
                    if entries == 1
                        && let Some(raw) = raw_num
                    {
                        return Ok(match raw.parse::<i64>().ok() {
                            Some(1 | 2) => MsgType::Normal,
                            Some(3) => MsgType::System,
                            _ => MsgType::Other,
                        });
                    }
                    Ok(MsgType::Other)
                }
            }
            deserializer.deserialize_any(V)
        }
    }

    struct Visitor<'a> {
        row_role: &'a str,
    }
    impl<'de> serde::de::Visitor<'de> for Visitor<'_> {
        type Value = MiniMaxMsgRoleInfo;
        fn expecting(
            &self,
            f: &mut std::fmt::Formatter<'_>,
        ) -> std::fmt::Result {
            f.write_str("a MiniMax display message JSON object")
        }
        fn visit_map<A: serde::de::MapAccess<'de>>(
            self,
            mut map: A,
        ) -> Result<MiniMaxMsgRoleInfo, A::Error> {
            let mut kind_non_empty = false;
            let mut msg_type = MsgType::MissingOrNull;
            let mut has_data_role = false;
            let mut data_role: Option<String> = None;
            while let Some(key) = map.next_key_seed(KeySeed)? {
                match key.as_ref() {
                    "kind" => {
                        if let Some(s) = map.next_value_seed(OptStrSeed)?
                            && !s.is_empty()
                        {
                            kind_non_empty = true;
                        }
                    }
                    "msg_type" => {
                        msg_type = map.next_value_seed(MsgTypeSeed)?;
                    }
                    "role" => {
                        has_data_role = true;
                        data_role = map
                            .next_value_seed(OptStrSeed)?
                            .map(std::borrow::Cow::into_owned);
                    }
                    _ => {
                        map.next_value::<serde::de::IgnoredAny>()?;
                    }
                }
            }
            if kind_non_empty {
                return Ok(MiniMaxMsgRoleInfo {
                    is_eligible_assistant: false,
                });
            }
            let effective_role = match msg_type {
                MsgType::System | MsgType::Other => "",
                MsgType::MissingOrNull | MsgType::Normal => {
                    if has_data_role {
                        data_role.as_deref().unwrap_or("")
                    } else {
                        self.row_role
                    }
                }
            };
            Ok(MiniMaxMsgRoleInfo {
                is_eligible_assistant: effective_role == "assistant",
            })
        }
    }

    if let Ok(text_str) = std::str::from_utf8(bytes) {
        let trimmed = text_str.trim_start_matches([' ', '\t', '\n', '\r']);
        if trimmed.starts_with('{') {
            let mut de = serde_json::Deserializer::from_str(trimmed);
            if let Ok(info) = serde::Deserializer::deserialize_map(
                &mut de,
                Visitor { row_role },
            ) && de.end().is_ok()
            {
                return Some(info.is_eligible_assistant);
            }
        }
    }
    let data = crate::compat::json::from_slice(bytes)
        .ok()
        .filter(Value::is_object)?;
    let kind = text(&data["kind"]);
    if !kind.is_empty() {
        return Some(false);
    }
    let role = if data["msg_type"] == 3 {
        "system"
    } else if !matches!(data["msg_type"].as_i64(), None | Some(1 | 2))
        || (!data["msg_type"].is_null() && !data["msg_type"].is_number())
    {
        "unknown"
    } else if let Some(v) = data.get("role") {
        text(v)
    } else {
        row_role
    };
    Some(role == "assistant")
}

struct MiniMaxUsageRowLite {
    turn_id: Option<String>,
    model: Option<String>,
    tokens: [i64; 5],
    cost: Option<f64>,
}

fn load_minimax_token_usage(
    connection: &Connection,
    unique_ids: &[&str],
) -> crate::Result<HashMap<String, Vec<MiniMaxUsageRowLite>>> {
    let mut usage_by_session: HashMap<String, Vec<MiniMaxUsageRowLite>> =
        HashMap::new();
    if !has_table(connection, "local_runtime_token_usage")? {
        return Ok(usage_by_session);
    }
    for chunk in unique_ids.chunks(500) {
        let ph = vec!["?"; chunk.len()].join(", ");
        let params: Vec<&dyn ToSql> =
            chunk.iter().map(|id| id as &dyn ToSql).collect();
        let mut stmt = connection.prepare(&format!(
            "SELECT session_id, turn_id, model, input_tokens, \
             output_tokens, reasoning_tokens, cache_read_tokens, \
             cache_write_tokens, cost_usd \
             FROM local_runtime_token_usage \
             WHERE session_id IN ({ph}) ORDER BY session_id, id"
        ))?;
        let mut qrows = stmt.query(params.as_slice())?;
        while let Some(r) = qrows.next()? {
            let ValueRef::Text(b) = r.get_ref(0)? else {
                continue;
            };
            let sid = std::str::from_utf8(b)?;
            let turn_id = match r.get_ref(1)? {
                ValueRef::Text(b) => Some(std::str::from_utf8(b)?.to_owned()),
                _ => None,
            };
            let model = match r.get_ref(2)? {
                ValueRef::Text(b) => {
                    let s = std::str::from_utf8(b)?;
                    (!s.is_empty()).then(|| s.to_owned())
                }
                _ => None,
            };
            #[allow(
                clippy::cast_possible_truncation,
                reason = "Matches minimax::count truncation for positive token counts"
            )]
            let tok = |idx: usize| -> crate::Result<i64> {
                Ok(match r.get_ref(idx)? {
                    ValueRef::Integer(n) => n.max(0),
                    ValueRef::Real(f) if f > 0.0 => f as i64,
                    _ => 0,
                })
            };
            let tokens = [tok(3)?, tok(4)?, tok(5)?, tok(6)?, tok(7)?];
            #[allow(
                clippy::cast_precision_loss,
                reason = "Matches serde_json::Value::as_f64 for SQLite cost_usd"
            )]
            let cost = match r.get_ref(8)? {
                ValueRef::Real(f) if f.is_finite() && f >= 0.0 => Some(f),
                ValueRef::Integer(n) if n >= 0 => Some(n as f64),
                _ => None,
            };
            let entry = MiniMaxUsageRowLite {
                turn_id,
                model,
                tokens,
                cost,
            };
            if let Some(list) = usage_by_session.get_mut(sid) {
                list.push(entry);
            } else {
                usage_by_session.insert(sid.to_owned(), vec![entry]);
            }
        }
    }
    Ok(usage_by_session)
}

fn load_minimax_turn_answers(
    connection: &Connection,
    usage_by_session: &HashMap<String, Vec<MiniMaxUsageRowLite>>,
) -> crate::Result<HashMap<String, HashMap<String, i64>>> {
    let sessions_with_turns: Vec<&str> = usage_by_session
        .iter()
        .filter_map(|(sid, rows)| {
            rows.iter()
                .any(|u| u.turn_id.is_some())
                .then_some(sid.as_str())
        })
        .collect();
    let mut answers_by_session: HashMap<String, HashMap<String, i64>> =
        HashMap::new();
    for chunk in sessions_with_turns.chunks(500) {
        let ph = vec!["?"; chunk.len()].join(", ");
        let params: Vec<&dyn ToSql> =
            chunk.iter().map(|id| id as &dyn ToSql).collect();
        let mut stmt = connection.prepare(&format!(
            "SELECT id, session_id, turn_id, role, data_json \
             FROM local_runtime_message_rows \
             WHERE session_id IN ({ph}) AND turn_id IS NOT NULL \
             AND (role = 'assistant' OR instr(data_json, '\"assistant\"') > 0) \
             ORDER BY session_id, id"
        ))?;
        let mut qrows = stmt.query(params.as_slice())?;
        while let Some(r) = qrows.next()? {
            let row_id: i64 = r.get(0)?;
            let ValueRef::Text(sb) = r.get_ref(1)? else {
                continue;
            };
            let ValueRef::Text(tb) = r.get_ref(2)? else {
                continue;
            };
            let sid = std::str::from_utf8(sb)?;
            let turn_id = std::str::from_utf8(tb)?;
            let row_role = match r.get_ref(3)? {
                ValueRef::Text(rb) => std::str::from_utf8(rb)?,
                _ => "",
            };
            let (ValueRef::Text(bytes) | ValueRef::Blob(bytes)) =
                r.get_ref(4)?
            else {
                continue;
            };
            if is_eligible_assistant_row(row_role, bytes) == Some(true) {
                answers_by_session
                    .entry(sid.to_owned())
                    .or_default()
                    .insert(turn_id.to_owned(), row_id);
            }
        }
    }
    Ok(answers_by_session)
}

struct MiniMaxBulkHeader {
    hidden_or_excluded: bool,
    unsupported_migration: bool,
    extra_data: Value,
    created_at_ms: Value,
    updated_at_ms: Value,
}

fn validate_minimax_bulk_header(
    session: &Session,
    header: &MiniMaxBulkHeader,
    msg_count: usize,
) -> crate::Result<()> {
    if header.hidden_or_excluded {
        return Err(Kind::MiniMax
            .missing_source(&session.source_path, Some(&session.id), Vec::new())
            .into());
    }
    if header.unsupported_migration {
        return Err(ProviderError::Message([
            "MiniMax Code session storage is unsupported or its display \
            migration is incomplete. Open the session in a compatible \
            MiniMax Code CLI to complete migration; agent-dump never \
            migrates source data.",
            "MiniMax Code 会话存储版本不受支持，或展示消息尚未完成迁移。\
            请使用兼容的 MiniMax Code CLI 打开会话完成迁移；\
            agent-dump 不会迁移源数据。",
        ])
        .into());
    }
    let extra =
        crate::providers::sqlite::connection::json_cell(&header.extra_data)?;
    if !extra.is_object() {
        return Err(ProviderError::invalid(format!(
            "Invalid MiniMax Code session metadata: {}",
            session.id
        ))
        .into());
    }
    let created_cell = if header.created_at_ms.is_null() {
        &header.updated_at_ms
    } else {
        &header.created_at_ms
    };
    if timestamp(created_cell).is_none()
        || timestamp(&header.updated_at_ms).is_none()
    {
        return Err(format!(
            "Invalid MiniMax Code session timestamp: {}",
            session.id
        )
        .into());
    }
    if msg_count == 0 {
        return Err(Kind::MiniMax
            .missing_source(&session.source_path, Some(&session.id), Vec::new())
            .into());
    }
    Ok(())
}

fn fold_minimax_usage(
    msg_count: usize,
    usage_rows: Option<&[MiniMaxUsageRowLite]>,
    answers: Option<&HashMap<String, i64>>,
    fallback_model: &str,
) -> SessionUsage {
    let Some(usage_rows) = usage_rows else {
        let totals = UsageTotals {
            messages: msg_count,
            ..UsageTotals::default()
        };
        return build_session_usage(totals, &[], fallback_model);
    };
    let mut sess_tokens = [0_i64; 5];
    let mut sess_cost = 0.0_f64;
    let mut sess_has_cost = false;
    let mut by_turn: HashMap<&str, Vec<&MiniMaxUsageRowLite>> = HashMap::new();
    for u in usage_rows {
        for (sum, &val) in sess_tokens.iter_mut().zip(&u.tokens) {
            *sum = sum.saturating_add(val);
        }
        if let Some(c) = u.cost {
            sess_has_cost = true;
            sess_cost += c;
        }
        if let Some(turn) = u.turn_id.as_deref() {
            by_turn.entry(turn).or_default().push(u);
        }
    }
    let mut ordered_samples: Vec<(i64, MessageUsageSample)> = Vec::new();
    if let Some(answers) = answers {
        for (turn, rows) in by_turn {
            let Some(&row_id) = answers.get(turn) else {
                continue;
            };
            let models: BTreeSet<Option<&str>> =
                rows.iter().map(|r| r.model.as_deref()).collect();
            let [model] = models.into_iter().collect::<Vec<_>>()[..] else {
                continue;
            };
            let mut turn_tokens = [0_i64; 5];
            let mut turn_cost = 0.0_f64;
            for r in rows {
                for (sum, &val) in turn_tokens.iter_mut().zip(&r.tokens) {
                    *sum = sum.saturating_add(val);
                }
                if let Some(c) = r.cost {
                    turn_cost += c;
                }
            }
            let input = u64::try_from(turn_tokens[0]).unwrap_or(0);
            let output = u64::try_from(turn_tokens[1])
                .unwrap_or(0)
                .saturating_add(u64::try_from(turn_tokens[2]).unwrap_or(0));
            let cache_read = u64::try_from(turn_tokens[3]).unwrap_or(0);
            let cache_write = u64::try_from(turn_tokens[4]).unwrap_or(0);
            ordered_samples.push((
                row_id,
                MessageUsageSample {
                    model: model.map(str::to_owned),
                    input_tokens: input,
                    output_tokens: output,
                    cache_read_tokens: cache_read,
                    cache_write_tokens: cache_write,
                    total_tokens: input.saturating_add(output),
                    cost_usd: Some(if turn_cost > 0.0 {
                        turn_cost
                    } else {
                        0.0
                    }),
                },
            ));
        }
    }
    ordered_samples.sort_by_key(|(row_id, _)| *row_id);
    let samples: Vec<MessageUsageSample> =
        ordered_samples.into_iter().map(|(_, s)| s).collect();
    let input_tokens = u64::try_from(sess_tokens[0]).unwrap_or(0);
    let output_tokens = u64::try_from(sess_tokens[1]).unwrap_or(0);
    let cache_read_tokens = u64::try_from(sess_tokens[3]).unwrap_or(0);
    let cache_write_tokens = u64::try_from(sess_tokens[4]).unwrap_or(0);
    let explicit_total =
        u64::try_from(sess_tokens.into_iter().fold(0_i64, i64::saturating_add))
            .unwrap_or(0);
    let total_tokens = if explicit_total > 0 {
        explicit_total
    } else {
        input_tokens.saturating_add(output_tokens)
    };
    let recorded_cost_usd =
        if sess_cost.is_finite() && (sess_has_cost || sess_cost > 0.0) {
            Some(sess_cost)
        } else {
            None
        };
    let totals = UsageTotals {
        messages: msg_count,
        input_tokens,
        output_tokens,
        cache_read_tokens,
        cache_write_tokens,
        total_tokens,
        recorded_cost_usd,
    };
    build_session_usage(totals, &samples, fallback_model)
}

pub fn read_usages_bulk(
    connection: &Connection,
    sessions: &[&Session],
) -> crate::Result<Vec<crate::Result<SessionUsage>>> {
    if sessions.is_empty() {
        return Ok(Vec::new());
    }
    let mut unique_ids: Vec<&str> =
        sessions.iter().map(|s| s.id.as_str()).collect();
    unique_ids.sort_unstable();
    unique_ids.dedup();
    let mut session_meta: HashMap<&str, &Session> =
        HashMap::with_capacity(unique_ids.len());
    for session in sessions {
        session_meta.entry(session.id.as_str()).or_insert(session);
    }

    let mut by_id: HashMap<String, crate::Result<SessionUsage>> =
        HashMap::with_capacity(unique_ids.len());

    for chunk in unique_ids.chunks(500) {
        let ph = vec!["?"; chunk.len()].join(", ");
        let params: Vec<&dyn ToSql> =
            chunk.iter().map(|id| id as &dyn ToSql).collect();

        let mut msg_counts: HashMap<String, usize> =
            HashMap::with_capacity(chunk.len());
        {
            let mut stmt = connection.prepare(&format!(
                "SELECT session_id, COUNT(*) FROM local_runtime_message_rows \
                 WHERE session_id IN ({ph}) GROUP BY session_id"
            ))?;
            let mut qrows = stmt.query(params.as_slice())?;
            while let Some(r) = qrows.next()? {
                let ValueRef::Text(b) = r.get_ref(0)? else {
                    continue;
                };
                let sid = std::str::from_utf8(b)?.to_owned();
                let cnt: i64 = r.get(1)?;
                msg_counts.insert(sid, usize::try_from(cnt).unwrap_or(0));
            }
        }

        let mut headers: HashMap<String, MiniMaxBulkHeader> =
            HashMap::with_capacity(chunk.len());
        {
            let mut stmt = connection.prepare(&format!(
                "SELECT s.session_id, s.visibility, s.parent_session_id, \
                 s.session_kind, s.columnar_version, s.extra_data_json, \
                 s.created_at_ms, s.updated_at_ms, (NOT EXISTS (SELECT 1 FROM \
                 local_runtime_message_row_migrations r WHERE r.session_id = \
                 s.session_id) AND EXISTS (SELECT 1 FROM \
                 local_runtime_messages l WHERE l.session_id = s.session_id \
                 AND trim(l.display_messages_json) <> '[]')) AS \
                 legacy_pending FROM local_runtime_sessions s WHERE \
                 s.session_id IN ({ph})"
            ))?;
            let mut qrows = stmt.query(params.as_slice())?;
            while let Some(r) = qrows.next()? {
                let sid = match r.get_ref(0)? {
                    ValueRef::Text(b) => std::str::from_utf8(b)?.to_owned(),
                    _ => continue,
                };
                let vis = match r.get_ref(1)? {
                    ValueRef::Text(b) => std::str::from_utf8(b)?,
                    _ => "",
                };
                let parent_empty = match r.get_ref(2)? {
                    ValueRef::Text(b) => b.is_empty(),
                    _ => true,
                };
                let kind = match r.get_ref(3)? {
                    ValueRef::Text(b) => std::str::from_utf8(b)?,
                    _ => "",
                };
                let columnar_ok = matches!(r.get_ref(4)?, ValueRef::Integer(3));
                let legacy_pending =
                    matches!(r.get_ref(8)?, ValueRef::Integer(n) if n != 0);
                headers.insert(
                    sid,
                    MiniMaxBulkHeader {
                        hidden_or_excluded: (vis == "hidden" && parent_empty)
                            || matches!(kind, "peek" | "cron" | "channel"),
                        unsupported_migration: !columnar_ok || legacy_pending,
                        extra_data: value_ref_to_json(r.get_ref(5)?)?,
                        created_at_ms: value_ref_to_json(r.get_ref(6)?)?,
                        updated_at_ms: value_ref_to_json(r.get_ref(7)?)?,
                    },
                );
            }
        }

        let usage_by_session = load_minimax_token_usage(connection, chunk)?;
        let answers_by_session =
            load_minimax_turn_answers(connection, &usage_by_session)?;

        for &sid in chunk {
            let Some(&session) = session_meta.get(sid) else {
                continue;
            };
            let Some(header) = headers.get(sid) else {
                by_id.insert(
                    sid.to_owned(),
                    Err(Kind::MiniMax
                        .missing_source(
                            &session.source_path,
                            Some(&session.id),
                            Vec::new(),
                        )
                        .into()),
                );
                continue;
            };
            let msg_count = msg_counts.get(sid).copied().unwrap_or(0);
            if let Err(err) =
                validate_minimax_bulk_header(session, header, msg_count)
            {
                by_id.insert(sid.to_owned(), Err(err));
                continue;
            }
            by_id.insert(
                sid.to_owned(),
                Ok(fold_minimax_usage(
                    msg_count,
                    usage_by_session.get(sid).map(Vec::as_slice),
                    answers_by_session.get(sid),
                    &session.model,
                )),
            );
        }
    }

    let mut out = Vec::with_capacity(sessions.len());
    for session in sessions {
        let res = match by_id.get(&session.id) {
            Some(Ok(u)) => Ok(u.clone()),
            Some(Err(e)) => Err(e.to_string().into()),
            None => Err(Kind::MiniMax
                .missing_source(
                    &session.source_path,
                    Some(&session.id),
                    Vec::new(),
                )
                .into()),
        };
        out.push(res);
    }
    Ok(out)
}

pub fn read(
    connection: &Connection,
    session: &Session,
) -> crate::Result<SessionData> {
    let row = rows(
        connection,
        "SELECT s.*, (NOT EXISTS (SELECT 1 FROM \
         local_runtime_message_row_migrations r WHERE r.session_id = \
         s.session_id) AND EXISTS (SELECT 1 FROM local_runtime_messages l \
         WHERE l.session_id = s.session_id AND \
         trim(l.display_messages_json) <> '[]')) AS legacy_pending \
         FROM local_runtime_sessions s WHERE s.session_id = ?1",
        &[&session.id],
    )?
    .into_iter()
    .next()
    .ok_or_else(|| {
        Kind::MiniMax.missing_source(
            &session.source_path,
            Some(&session.id),
            Vec::new(),
        )
    })?;
    if (row["visibility"] == "hidden"
        && text(&row["parent_session_id"]).is_empty())
        || matches!(text(&row["session_kind"]), "peek" | "cron" | "channel")
    {
        return Err(Kind::MiniMax
            .missing_source(&session.source_path, Some(&session.id), Vec::new())
            .into());
    }
    if row["columnar_version"] != 3 || truthy(&row["legacy_pending"]) {
        return Err(ProviderError::Message([
            "MiniMax Code session storage is unsupported or its display \
            migration is incomplete. Open the session in a compatible \
            MiniMax Code CLI to complete migration; agent-dump never \
            migrates source data.",
            "MiniMax Code 会话存储版本不受支持，或展示消息尚未完成迁移。\
            请使用兼容的 MiniMax Code CLI 打开会话完成迁移；\
            agent-dump 不会迁移源数据。",
        ])
        .into());
    }
    let id = string(&row["session_id"]);
    let extra = crate::providers::sqlite::connection::json_cell(
        &row["extra_data_json"],
    )?;
    if !extra.is_object() {
        return Err(ProviderError::invalid(format!(
            "Invalid MiniMax Code session metadata: {id}"
        ))
        .into());
    }
    let raw_messages = rows(connection, MESSAGES, &[&session.id])?;
    if raw_messages.is_empty() {
        return Err(Kind::MiniMax
            .missing_source(&session.source_path, Some(&session.id), Vec::new())
            .into());
    }
    let created = if row["created_at_ms"].is_null() {
        &row["updated_at_ms"]
    } else {
        &row["created_at_ms"]
    };
    let created = timestamp(created).ok_or_else(|| {
        format!("Invalid MiniMax Code session timestamp: {id}")
    })?;
    let mut updated = timestamp(&row["updated_at_ms"]).ok_or_else(|| {
        format!("Invalid MiniMax Code session timestamp: {id}")
    })?;
    for raw in &raw_messages {
        if let Some(ts) = timestamp(&raw["created_at_ms"])
            && ts > updated
        {
            updated = ts;
        }
    }
    let mut messages = raw_messages
        .iter()
        .map(decode)
        .collect::<crate::Result<Vec<_>>>()?;
    let usage = if has_table(connection, "local_runtime_token_usage")? {
        rows(
            connection,
            "SELECT * FROM local_runtime_token_usage WHERE session_id = ? ORDER BY id",
            &[&session.id],
        )?
    } else {
        Vec::new()
    };
    for u in &usage {
        if let Some(ts) = timestamp(&u["ts"])
            && ts > updated
        {
            updated = ts;
        }
    }
    let directory = text(&row["workspace_dir"]);
    let resolved_title = title(text(&row["title"]))
        .or_else(|| prompt_from_messages(&messages))
        .or_else(|| crate::providers::title::basename(directory))
        .or_else(|| crate::providers::title::normalize_title(&id))
        .unwrap_or_else(|| "Untitled Session".into());
    let mut current = Session::new(
        id,
        resolved_title,
        session.source_path.clone(),
        created,
        updated,
    );
    current.directory = directory.into();
    current.model = text(&extra["effectiveModel"]).trim().into();
    current.message_count = Some(messages.len());
    let stats = attach(&mut messages, &usage);
    let mut payload = current.payload(messages, stats);
    payload.directory = row["workspace_dir"].clone();
    payload
        .extra
        .insert("model".into(), extra["effectiveModel"].clone());
    payload
        .extra
        .insert("parent_session_id".into(), row["parent_session_id"].clone());
    Ok(payload)
}

#[derive(Default)]
struct Usage {
    tokens: [i64; 5],
    cost: f64,
    has_cost: bool,
}

impl Usage {
    fn add(&mut self, row: &Value) {
        for (total, field) in self.tokens.iter_mut().zip([
            "input_tokens",
            "output_tokens",
            "reasoning_tokens",
            "cache_read_tokens",
            "cache_write_tokens",
        ]) {
            *total = total.saturating_add(count(&row[field]));
        }
        if let Some(cost) = row["cost_usd"]
            .as_f64()
            .filter(|cost| cost.is_finite() && *cost >= 0.0)
        {
            self.has_cost = true;
            self.cost += cost;
        }
    }
}

fn attach(messages: &mut [Message], usage: &[Value]) -> Stats {
    let mut answers = HashMap::new();
    for (index, message) in messages.iter().enumerate() {
        if message.role == "assistant"
            && message.mode.is_none()
            && let Some(turn) =
                message.extra.get("turn_id").and_then(Value::as_str)
        {
            answers.insert(turn.to_owned(), index);
        }
    }
    let mut session = Usage::default();
    let mut turns: HashMap<&str, Vec<&Value>> = HashMap::new();
    for row in usage {
        session.add(row);
        if let Some(turn) = row["turn_id"].as_str() {
            turns.entry(turn).or_default().push(row);
        }
    }
    for (turn, rows) in turns {
        let Some(&index) = answers.get(turn) else {
            continue;
        };
        let models: BTreeSet<_> = rows
            .iter()
            .map(|row| row["model"].as_str().filter(|model| !model.is_empty()))
            .collect();
        let [model] = models.into_iter().collect::<Vec<_>>()[..] else {
            continue;
        };
        let mut total = Usage::default();
        for row in rows {
            total.add(row);
        }
        let [input, output, reasoning, read, write] = total.tokens;
        let message = &mut messages[index];
        message.model = model.map(Value::from);
        message.tokens.clone_from(
            json!({
                "input": input,
                "output": output,
                "reasoning": reasoning,
                "cache": {"read": read, "write": write}
            })
            .as_object()
            .unwrap(),
        );
        if total.cost > 0.0 {
            message.cost = crate::compat::json::float(total.cost);
        }
    }
    let mut stats = Stats {
        message_count: messages.len(),
        ..Default::default()
    };
    if !usage.is_empty() {
        let tokens = session.tokens;
        stats.total_input_tokens = tokens[0].into();
        stats.total_output_tokens = tokens[1].into();
        stats.total_cache_read_tokens = u64::try_from(tokens[3]).unwrap_or(0);
        stats.total_cache_write_tokens = u64::try_from(tokens[4]).unwrap_or(0);
        stats.total_cost = crate::compat::json::float(session.cost);
        stats.has_recorded_cost = session.has_cost;
        stats.total_tokens =
            Some(tokens.into_iter().fold(0_i64, i64::saturating_add).into());
    }
    stats
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "Token counts are integral; out-of-range values saturate"
)]
fn count(value: &Value) -> i64 {
    value.as_f64().filter(|count| *count > 0.0).unwrap_or(0.0) as i64
}

fn decode(row: &Value) -> crate::Result<Message> {
    let id = string(&row["msg_id"]);
    let data =
        crate::providers::sqlite::connection::json_cell(&row["data_json"])?;
    if !data.is_object() || data["msg_id"] != row["msg_id"] {
        return Err(ProviderError::invalid(format!(
            "Invalid MiniMax Code display message: {id}"
        ))
        .into());
    }
    let time = integer(&row["created_at_ms"]);
    let kind = text(&data["kind"]);
    let role = if data["msg_type"] == 3 {
        "system"
    } else if !matches!(data["msg_type"].as_i64(), None | Some(1 | 2))
        || (!data["msg_type"].is_null() && !data["msg_type"].is_number())
    {
        "unknown"
    } else {
        text(data.get("role").unwrap_or_else(|| &row["role"]))
    };
    let role = if role == "user"
        && text(&data["msg_content"])
            .trim_start()
            .starts_with("<permission-response>")
    {
        "custom"
    } else {
        role
    };
    let mut message =
        Message::new(string(&row["msg_id"]), role, time, Vec::new());
    if !kind.is_empty() {
        message.mode = Some(kind.into());
    }
    for field in ["turn_id", "source"] {
        message.extra.insert(field.into(), row[field].clone());
    }
    for field in ["kind", "finish_reason"] {
        message.extra.insert(field.into(), data[field].clone());
    }
    let empty = json!([]);
    let attachments = objects(data.get("attachments").unwrap_or(&empty))
        .map_err(|_| {
            ProviderError::invalid(format!(
                "Invalid MiniMax Code attachments: {id}"
            ))
        })?;
    let records: Vec<Value> = attachments.iter().map(attachment).collect();
    message
        .extra
        .insert("attachments".into(), records.clone().into());
    if !matches!(message.role.as_str(), "user" | "assistant" | "tool") {
        message
            .parts
            .push(Part::event("minimax_event".into(), data, time));
        return Ok(message);
    }
    if !kind.is_empty() {
        message.parts.push(Part::text(label(kind), time));
    }
    for field in ["thinking_content", "msg_content"] {
        match &data[field] {
            Value::String(value) if !value.is_empty() => {
                message.parts.push(if field == "thinking_content" {
                    Part::Reasoning(TextPart {
                        text: value.clone(),
                        time_created: time,
                    })
                } else {
                    Part::text(value.clone(), time)
                });
            }
            Value::Null | Value::String(_) => (),
            _ => {
                return Err(ProviderError::invalid(format!(
                    "Invalid MiniMax Code {field}: {id}"
                ))
                .into());
            }
        }
    }
    for (item, record) in attachments.iter().zip(&records) {
        let name = [
            &record["path"],
            &item["desktop_path"],
            &record["name"],
            &record["asset_id"],
            &record["url"],
        ]
        .into_iter()
        .find_map(|value| value.as_str().filter(|name| !name.is_empty()));
        if let Some(name) = name {
            let mime = record["mime_type"]
                .as_str()
                .filter(|mime| !mime.is_empty())
                .map(|mime| format!(" ({mime})"))
                .unwrap_or_default();
            message
                .parts
                .push(Part::text(format!("Attachment: {name}{mime}"), time));
        }
    }
    let mut children = BTreeSet::new();
    for tool in
        objects(data.get("tool_calls").unwrap_or(&empty)).map_err(|_| {
            ProviderError::invalid(format!(
                "Invalid MiniMax Code tool_calls: {id}"
            ))
        })?
    {
        let Some(name) =
            tool["tool_name"].as_str().filter(|name| !name.is_empty())
        else {
            continue;
        };
        let id = tool["tool_call_id"].as_str().ok_or_else(|| {
            ProviderError::invalid(format!(
                "Invalid MiniMax Code tool call: {id}"
            ))
        })?;
        let output = parse_json(&tool["tool_call_result_data"]);
        let failed = tool["tool_call_status"] == 3
            || output["isError"] == true
            || !output["error"].is_null();
        let status = match integer(&tool["tool_call_status"]) {
            _ if failed => "error",
            1 => "running",
            2 => "completed",
            4 | 5 => "pending",
            _ => "unknown",
        };
        if name == "task" || name.starts_with("task_") {
            let details = &output["details"];
            if let Some(child) = details["sub_session_id"]
                .as_str()
                .or_else(|| details["session_id"].as_str())
            {
                children.insert(child.to_owned());
            }
        }
        let mut state = json!({
            "status": status,
            "input": parse_json(
                tool.get("tool_call_args")
                    .unwrap_or_else(|| &tool["tool_call_args_delta"])
            ),
            "output": output,
            "duration_ms": tool["tool_call_duration_ms"]
        });
        if failed {
            state["error"] = [&output["error"], &output["text"]]
                .into_iter()
                .find(|value| !value.is_null())
                .unwrap_or(&output)
                .clone();
        }
        message.parts.push(Part::tool(name, id, state, time));
    }
    if let Some(error) =
        data["error"].as_str().filter(|error| !error.is_empty())
    {
        message.parts.push(Part::text(error.into(), time));
    }
    if children.len() == 1 {
        message.subagent_id = children.pop_first();
    }
    Ok(message)
}

fn label(kind: &str) -> String {
    match kind {
        "compaction_start" => "Context compaction started",
        "compaction" => "Context compacted",
        "compaction_failed" => "Context compaction failed",
        "review_start" => "Review started",
        "review_result" => "Review result",
        "review_failed" => "Review failed",
        "review_aborted" => "Review aborted",
        "review_interrupted" => "Review interrupted",
        _ => return format!("Event: {kind}"),
    }
    .into()
}

fn attachment(item: &Value) -> Value {
    let first = |values: &[&Value]| {
        values
            .iter()
            .find(|v| truthy(v))
            .copied()
            .unwrap_or(values[values.len() - 1])
            .clone()
    };
    json!({
        "name": first(&[
            &item["meta"]["fileName"],
            &item["file_name"],
            &item["fileName"]
        ]),
        "path": first(&[
            &item["local"]["filePath"],
            &item["file_path"],
            &item["filePath"]
        ]),
        "mime_type": first(&[
            &item["meta"]["mimeType"],
            &item["mime_type"],
            &item["mimeType"]
        ]),
        "type": first(&[&item["meta"]["attachmentType"], &item["type"]]),
        "size": item["meta"]["sizeBytes"],
        "url": item["cloud"]["url"],
        "asset_id": first(&[
            &item["local"]["assetId"],
            &item["asset_id"],
            &item["assetId"]
        ])
    })
}
