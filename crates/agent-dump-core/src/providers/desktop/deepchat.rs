use crate::compat::value::{integer, parse_json, string, text};
use crate::providers::contract::{MessageUsageSample, build_session_usage};
use crate::providers::desktop::{Cutoff, Kind, has_tables, timestamp};
use crate::providers::error::ProviderError;
use crate::providers::sqlite::connection::{
    Hasher64, each_row, has_column, has_table, rows, table_columns,
};
use crate::session::timestamp::Timestamp;
use crate::session::usage::{SessionUsage, UsageTotals};
use crate::session::{
    ImagePart, Message, Part, PlanPart, Session, SessionData, Stats, TextPart,
};
use rusqlite::{Connection, ToSql, types::ValueRef};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::Path;

pub fn sessions(
    connection: &Connection,
    path: &Path,
    id: Option<&str>,
    cutoff: Option<Cutoff>,
) -> crate::Result<Vec<Session>> {
    if !has_tables(
        connection,
        &["new_sessions", "deepchat_sessions", "deepchat_messages"],
    )? {
        return Err(ProviderError::capability(
            [
                "This database does not contain the supported DeepChat session tables.",
                "数据库不包含受支持的 DeepChat 会话表。",
            ],
            [
                "Use the current app_db/agent.db database. Legacy chat.db is not supported.",
                "请使用当前版本的 app_db/agent.db 数据库，\
                暂不支持旧版 chat.db。",
            ],
            vec![crate::storage::source_io::path_text(path)],
        )
        .into());
    }
    let has_blocks = has_table(connection, "deepchat_assistant_blocks")?;
    let has_user_msgs = has_table(connection, "deepchat_user_messages")?;
    let has_usage = has_table(connection, "deepchat_usage_stats")?;
    let session_cols = table_columns(connection, "new_sessions")?;
    let has_parent_col = session_cols.contains("parent_session_id");
    let has_project_dir = session_cols.contains("project_dir");
    let mut parents = if has_parent_col {
        load_parents(connection)?
    } else {
        HashMap::new()
    };
    let (_, delegation_parents) = load_live_delegations(connection)?;
    for (child, parent) in &delegation_parents {
        parents
            .entry(child.clone())
            .or_insert_with(|| parent.clone());
    }

    let effective_cutoff = match (id, cutoff) {
        (None, Some(Cutoff::Created(val))) => {
            let any_older: bool = connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM new_sessions \
                 WHERE is_draft = 0 AND (created_at IS NULL OR created_at < ?1))",
                [val],
                |r| r.get(0),
            )?;
            any_older.then_some(Cutoff::Created(val))
        }
        (None, Some(Cutoff::Updated(val))) => {
            let any_older: bool = connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM new_sessions \
                 WHERE is_draft = 0 AND (updated_at IS NULL OR updated_at < ?1))",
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
    let (msg_filter, blk_filter, use_filter, outer_where) =
        if let Some(session_id) = &id {
            params.push(session_id);
            (
                " WHERE session_id = ?1",
                " WHERE m.session_id = ?1",
                " WHERE session_id = ?1",
                "WHERE s.is_draft = 0 AND s.id = ?1",
            )
        } else if let Some(cutoff_mode) = effective_cutoff {
            if let Some(val) = &cutoff_value {
                params.push(val);
            }
            match cutoff_mode {
                Cutoff::Created(_) => {
                    ctes.push(
                        "target(id) AS MATERIALIZED (SELECT id FROM \
                        new_sessions WHERE is_draft = 0 AND created_at >= ?1)"
                            .to_owned(),
                    );
                }
                Cutoff::Updated(_) => {
                    let mut target_arms = vec![
                        "SELECT id FROM new_sessions WHERE is_draft = 0 AND \
                        updated_at >= ?1",
                        "SELECT session_id FROM deepchat_messages WHERE \
                        updated_at >= ?1",
                    ];
                    if has_blocks {
                        target_arms.push(
                            "SELECT m.session_id FROM \
                            deepchat_assistant_blocks b CROSS JOIN \
                            deepchat_messages m ON m.id = b.message_id WHERE \
                            b.updated_at >= ?1",
                        );
                    }
                    if has_usage {
                        target_arms.push(
                            "SELECT session_id FROM deepchat_usage_stats \
                            WHERE created_at >= ?1",
                        );
                    }
                    ctes.push(format!(
                        "target(id) AS MATERIALIZED ({})",
                        target_arms.join(" UNION ")
                    ));
                }
            }
            (
                " WHERE session_id IN (SELECT id FROM target)",
                " WHERE m.session_id IN (SELECT id FROM target)",
                " WHERE session_id IN (SELECT id FROM target)",
                "WHERE s.is_draft = 0 AND s.id IN (SELECT id FROM target)",
            )
        } else {
            ("", "", "", "WHERE s.is_draft = 0")
        };

    ctes.push(format!(
        "msg_agg AS (SELECT session_id, COUNT(*) AS message_count, \
        MAX(updated_at) AS msg_time, \
        SUM(COALESCE(updated_at, 0)) AS fp_msg_utsum, \
        SUM(COALESCE(octet_length(content), 0)) AS fp_msg_cbytes, \
        SUM(COALESCE(octet_length(metadata), 0)) AS fp_msg_mbytes, \
        MIN(COALESCE(substr(content, 1, 64), '')) AS fp_msg_cmin, \
        MAX(COALESCE(substr(content, 1, 64), '')) AS fp_msg_cmax, \
        MIN(COALESCE(substr(metadata, 1, 64), '')) AS fp_msg_mmin, \
        MAX(COALESCE(substr(metadata, 1, 64), '')) AS fp_msg_mmax \
        FROM deepchat_messages{msg_filter} GROUP BY session_id)"
    ));
    let mut select_fp = vec![
        "m.fp_msg_utsum",
        "m.fp_msg_cbytes",
        "m.fp_msg_mbytes",
        "m.fp_msg_cmin",
        "m.fp_msg_cmax",
        "m.fp_msg_mmin",
        "m.fp_msg_mmax",
    ];
    let mut joins = String::from("JOIN msg_agg m ON m.session_id = s.id");
    let mut activity_parts = vec!["SELECT m.msg_time AS t"];
    if has_blocks {
        ctes.push(format!(
            "blk_agg AS (SELECT m.session_id, COUNT(*) AS fp_blk_cnt, \
            MAX(b.updated_at) AS blk_time, \
            SUM(COALESCE(b.updated_at, 0)) AS fp_blk_utsum, \
            SUM(COALESCE(octet_length(b.text_content), 0)) AS fp_blk_tbytes, \
            SUM(COALESCE(octet_length(b.tool_response), 0)) AS fp_blk_rbytes, \
            SUM(COALESCE(octet_length(b.extra_json), 0)) AS fp_blk_ebytes, \
            MIN(COALESCE(substr(b.text_content, 1, 64), '')) AS fp_blk_tmin, \
            MAX(COALESCE(substr(b.text_content, 1, 64), '')) AS fp_blk_tmax \
            FROM deepchat_assistant_blocks b JOIN deepchat_messages m ON m.id \
            = b.message_id{blk_filter} GROUP BY m.session_id)"
        ));
        joins.push_str(" LEFT JOIN blk_agg b ON b.session_id = s.id");
        activity_parts.push("SELECT b.blk_time");
        select_fp.extend([
            "b.fp_blk_cnt",
            "b.fp_blk_utsum",
            "b.fp_blk_tbytes",
            "b.fp_blk_rbytes",
            "b.fp_blk_ebytes",
            "b.fp_blk_tmin",
            "b.fp_blk_tmax",
        ]);
    }
    if has_user_msgs {
        ctes.push(format!(
            "usr_agg AS (SELECT m.session_id, COUNT(*) AS fp_usr_cnt, \
            SUM(COALESCE(octet_length(u.text), 0)) AS fp_usr_bytes, \
            MIN(COALESCE(substr(u.text, 1, 64), '')) AS fp_usr_min, \
            MAX(COALESCE(substr(u.text, 1, 64), '')) AS fp_usr_max \
            FROM deepchat_user_messages u JOIN deepchat_messages m ON m.id = \
            u.message_id{blk_filter} GROUP BY m.session_id)"
        ));
        joins.push_str(" LEFT JOIN usr_agg um ON um.session_id = s.id");
        select_fp.extend([
            "um.fp_usr_cnt",
            "um.fp_usr_bytes",
            "um.fp_usr_min",
            "um.fp_usr_max",
        ]);
    }
    if has_usage {
        ctes.push(format!(
            "use_agg AS (SELECT session_id, COUNT(*) AS fp_use_cnt, \
            MAX(created_at) AS use_time, \
            SUM(COALESCE(input_tokens, 0)) AS fp_use_in, \
            SUM(COALESCE(output_tokens, 0)) AS fp_use_out, \
            SUM(COALESCE(total_tokens, 0)) AS fp_use_tot, \
            SUM(COALESCE(cached_input_tokens, 0)) AS fp_use_cr, \
            SUM(COALESCE(cache_write_input_tokens, 0)) AS fp_use_cw, \
            MIN(COALESCE(model_id, '')) AS fp_use_mmin, \
            MAX(COALESCE(model_id, '')) AS fp_use_mmax \
            FROM deepchat_usage_stats{use_filter} GROUP BY session_id)"
        ));
        joins.push_str(" LEFT JOIN use_agg u ON u.session_id = s.id");
        activity_parts.push("SELECT u.use_time");
        select_fp.extend([
            "u.fp_use_cnt",
            "u.fp_use_in",
            "u.fp_use_out",
            "u.fp_use_tot",
            "u.fp_use_cr",
            "u.fp_use_cw",
            "u.fp_use_mmin",
            "u.fp_use_mmax",
        ]);
    }
    let activity = if activity_parts.len() == 1 {
        "m.msg_time".to_owned()
    } else {
        format!(
            "(SELECT MAX(t) FROM ({}))",
            activity_parts.join(" UNION ALL ")
        )
    };
    let parent_col = if has_parent_col {
        "s.parent_session_id"
    } else {
        "NULL"
    };
    let project_col = if has_project_dir {
        "s.project_dir"
    } else {
        "NULL"
    };
    let fp_cols = select_fp.join(", ");
    let fp_count = select_fp.len();
    let sql = format!(
        "WITH {} SELECT s.id, s.title, {project_col}, {parent_col}, \
        s.created_at, s.updated_at, d.model_id, d.provider_id, \
        m.message_count, {activity} AS activity, {fp_cols} \
        FROM new_sessions s LEFT JOIN deepchat_sessions d ON d.id = s.id \
        {joins} {outer_where} ORDER BY s.created_at DESC, s.id",
        ctes.join(", ")
    );
    let mut stmt = connection.prepare(&sql)?;
    let mut qrows = stmt.query(params.as_slice())?;
    let mut sessions = Vec::new();
    while let Some(r) = qrows.next()? {
        let msg_count_i64 = match r.get_ref(8)? {
            ValueRef::Integer(n) => n,
            _ => 0,
        };
        if msg_count_i64 <= 0 {
            continue;
        }
        let session_id = match r.get_ref(0)? {
            ValueRef::Text(b) => std::str::from_utf8(b)?.to_owned(),
            _ => continue,
        };
        if !rooted(&parents, &session_id) {
            continue;
        }
        let mut h = Hasher64::default();
        for col in 0..(10 + fp_count) {
            h.write_value_ref(r.get_ref(col)?);
        }
        if let Some(parent) = delegation_parents.get(&session_id) {
            h.write_str(parent);
        }
        let fp = format!("deepchat:{:016x}", h.finish());

        let title_str = match r.get_ref(1)? {
            ValueRef::Text(b) => std::str::from_utf8(b)?,
            _ => "",
        };
        let project_val = value_ref_to_json(r.get_ref(2)?)?;
        let parent_val = value_ref_to_json(r.get_ref(3)?)?;
        let created_val = value_ref_to_json(r.get_ref(4)?)?;
        let updated_val = value_ref_to_json(r.get_ref(5)?)?;
        let model_val = value_ref_to_json(r.get_ref(6)?)?;
        let provider_val = value_ref_to_json(r.get_ref(7)?)?;
        let activity_val = value_ref_to_json(r.get_ref(9)?)?;

        let updated = [&updated_val, &activity_val]
            .into_iter()
            .filter_map(timestamp)
            .max()
            .unwrap_or(Timestamp::UNIX_EPOCH);
        let mut session = Session::new(
            session_id,
            title_from_str(title_str),
            path.to_owned(),
            timestamp(&created_val).unwrap_or(Timestamp::UNIX_EPOCH),
            updated,
        );
        session.directory = text(&project_val).into();
        session.model = text(&model_val).trim().into();
        session.message_count = usize::try_from(msg_count_i64).ok();
        session.source_metadata = json!({
            "project_dir": project_val,
            "parent_session_id": parent_val,
            "model_id": model_val,
            "provider_id": provider_val,
            "fingerprint": fp,
        });
        sessions.push(session);
    }
    Ok(sessions)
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

fn title_from_str(value: &str) -> String {
    crate::providers::text::clean(value)
        .lines()
        .find_map(crate::providers::title::normalize_title)
        .unwrap_or_else(|| "Untitled Session".into())
}

fn load_parents(
    connection: &Connection,
) -> crate::Result<HashMap<String, String>> {
    let mut parents = HashMap::new();
    if !has_column(connection, "new_sessions", "parent_session_id")? {
        return Ok(parents);
    }
    each_row(
        connection,
        "SELECT id, parent_session_id FROM new_sessions \
         WHERE is_draft = 0 AND parent_session_id IS NOT NULL",
        &[],
        |row| {
            parents
                .insert(string(&row["id"]), string(&row["parent_session_id"]));
            Ok(())
        },
    )?;
    Ok(parents)
}

fn load_live_delegations(
    connection: &Connection,
) -> crate::Result<(HashMap<String, String>, HashMap<String, String>)> {
    load_live_delegations_for(connection, None)
}

fn load_live_delegations_for(
    connection: &Connection,
    session_id: Option<&str>,
) -> crate::Result<(HashMap<String, String>, HashMap<String, String>)> {
    let mut delegations = HashMap::new();
    let mut parents = HashMap::new();
    if !has_table(connection, "live_delegations")? {
        return Ok((delegations, parents));
    }
    let (sql, params): (&str, Vec<&dyn ToSql>) = match &session_id {
        Some(id) => (
            "SELECT d.delegation_id, d.parent_session_id, d.child_session_id \
             FROM live_delegations d JOIN new_sessions s ON s.id = \
             d.parent_session_id WHERE s.is_draft = 0 AND d.child_session_id \
             IS NOT NULL AND d.child_session_id <> '' AND \
             (d.parent_session_id = ?1 OR d.child_session_id = ?1) \
             ORDER BY d.parent_session_id, d.delegation_id",
            vec![id],
        ),
        None => (
            "SELECT d.delegation_id, d.parent_session_id, d.child_session_id \
             FROM live_delegations d JOIN new_sessions s ON s.id = \
             d.parent_session_id WHERE s.is_draft = 0 AND d.child_session_id \
             IS NOT NULL AND d.child_session_id <> '' ORDER BY \
             d.parent_session_id, d.delegation_id",
            Vec::new(),
        ),
    };
    each_row(connection, sql, &params, |row| {
        if let (Some(did), Some(pid), Some(cid)) = (
            name(&row["delegation_id"]),
            name(&row["parent_session_id"]),
            name(&row["child_session_id"]),
        ) {
            delegations.insert(did, cid.clone());
            parents.entry(cid).or_insert(pid);
        }
        Ok(())
    })?;
    Ok((delegations, parents))
}

fn rooted(parents: &HashMap<String, String>, id: &str) -> bool {
    let mut seen = HashSet::new();
    let mut node = id;
    while let Some(parent) = parents.get(node) {
        if !seen.insert(node) {
            return false;
        }
        node = parent;
    }
    true
}

struct DeepChatAccum {
    messages: usize,
    samples: Vec<MessageUsageSample>,
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "Matches deepchat::count truncation for token counts"
)]
const fn value_ref_num_i64(value: ValueRef<'_>) -> Option<i64> {
    match value {
        ValueRef::Integer(n) => Some(n),
        ValueRef::Real(f) => Some(f as i64),
        _ => None,
    }
}

fn load_deepchat_ledgers_chunk(
    connection: &Connection,
    ph: &str,
    params: &[&dyn ToSql],
) -> crate::Result<HashMap<String, Ledger>> {
    let mut ledgers: HashMap<String, Ledger> = HashMap::new();
    let mut stmt = connection.prepare(&format!(
        "SELECT session_id, message_id, model_id, provider_id, \
         input_tokens, output_tokens, total_tokens, cached_input_tokens, \
         cache_write_input_tokens FROM deepchat_usage_stats \
         WHERE session_id IN ({ph}) ORDER BY session_id, usage_id"
    ))?;
    let mut qrows = stmt.query(params)?;
    while let Some(r) = qrows.next()? {
        let ValueRef::Text(sb) = r.get_ref(0)? else {
            continue;
        };
        let sid = std::str::from_utf8(sb)?;
        let in_opt = value_ref_num_i64(r.get_ref(4)?);
        let out_opt = value_ref_num_i64(r.get_ref(5)?);
        let tot_opt = value_ref_num_i64(r.get_ref(6)?);
        if in_opt.is_none() && out_opt.is_none() && tot_opt.is_none() {
            continue;
        }
        let tokens = if in_opt.is_some() || out_opt.is_some() {
            let raw = in_opt.unwrap_or(0);
            let input = raw.max(0);
            let output = out_opt.unwrap_or(0).max(0);
            let read = value_ref_num_i64(r.get_ref(7)?).unwrap_or(0).max(0);
            let write = value_ref_num_i64(r.get_ref(8)?).unwrap_or(0).max(0);
            [
                input,
                output,
                read.min(input),
                write.min(raw.saturating_sub(read).max(0)),
            ]
        } else {
            [0; 4]
        };
        let ledger = if let Some(l) = ledgers.get_mut(sid) {
            l
        } else {
            ledgers.entry(sid.to_owned()).or_default()
        };
        ledger.input = ledger.input.saturating_add(tokens[0]);
        ledger.output = ledger.output.saturating_add(tokens[1]);
        let mid = match r.get_ref(1)? {
            ValueRef::Text(b) => {
                let s = std::str::from_utf8(b)?;
                (!s.is_empty()).then(|| s.to_owned())
            }
            _ => None,
        };
        let Some(mid) = mid else {
            continue;
        };
        let model = match r.get_ref(2)? {
            ValueRef::Text(b) => {
                let s = std::str::from_utf8(b)?;
                (!s.is_empty()).then(|| s.to_owned())
            }
            _ => None,
        };
        let provider = match r.get_ref(3)? {
            ValueRef::Text(b) => {
                let s = std::str::from_utf8(b)?;
                (!s.is_empty()).then(|| s.to_owned())
            }
            _ => None,
        };
        let usage = ledger.messages.entry(mid).or_default();
        usage.model = model;
        usage.provider = provider;
        for (sum, val) in usage.tokens.iter_mut().zip(tokens) {
            *sum = sum.saturating_add(val);
        }
    }
    Ok(ledgers)
}

pub fn read_usages_bulk(
    connection: &Connection,
    sessions: &[&Session],
) -> crate::Result<Vec<crate::Result<SessionUsage>>> {
    if sessions.is_empty() {
        return Ok(Vec::new());
    }
    let has_usage_table = has_table(connection, "deepchat_usage_stats")?;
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

        let mut session_models: HashMap<String, Option<String>> =
            HashMap::with_capacity(chunk.len());
        {
            let mut stmt = connection.prepare(&format!(
                "SELECT s.id, d.model_id FROM new_sessions s \
                 LEFT JOIN deepchat_sessions d ON d.id = s.id \
                 WHERE s.id IN ({ph})"
            ))?;
            let mut qrows = stmt.query(params.as_slice())?;
            while let Some(r) = qrows.next()? {
                let sid = match r.get_ref(0)? {
                    ValueRef::Text(b) => std::str::from_utf8(b)?.to_owned(),
                    _ => continue,
                };
                let model_id = match r.get_ref(1)? {
                    ValueRef::Text(b) => {
                        let s = std::str::from_utf8(b)?;
                        (!s.is_empty()).then(|| s.to_owned())
                    }
                    _ => None,
                };
                session_models.insert(sid, model_id);
            }
        }

        let mut ledgers = if has_usage_table {
            load_deepchat_ledgers_chunk(connection, &ph, params.as_slice())?
        } else {
            HashMap::new()
        };

        let mut accums: HashMap<String, DeepChatAccum> =
            HashMap::with_capacity(chunk.len());
        {
            let mut stmt = connection.prepare(&format!(
                "SELECT session_id, id, role, metadata FROM deepchat_messages \
                 WHERE session_id IN ({ph}) ORDER BY session_id, order_seq, id"
            ))?;
            let mut qrows = stmt.query(params.as_slice())?;
            while let Some(r) = qrows.next()? {
                let sid = match r.get_ref(0)? {
                    ValueRef::Text(b) => std::str::from_utf8(b)?,
                    _ => continue,
                };
                if !session_models.contains_key(sid) {
                    continue;
                }
                let mid = match r.get_ref(1)? {
                    ValueRef::Text(b) => std::str::from_utf8(b)?,
                    _ => continue,
                };
                let role = match r.get_ref(2)? {
                    ValueRef::Text(b) => std::str::from_utf8(b)?,
                    _ => "",
                };
                let accum = if let Some(a) = accums.get_mut(sid) {
                    a
                } else {
                    accums.entry(sid.to_owned()).or_insert_with(|| {
                        DeepChatAccum {
                            messages: 0,
                            samples: Vec::new(),
                        }
                    })
                };
                accum.messages += 1;

                let is_assistant = role == "assistant";
                let has_ledger_msg = ledgers
                    .get(sid)
                    .is_some_and(|l| l.messages.contains_key(mid));
                if !is_assistant && !has_ledger_msg {
                    continue;
                }

                let meta_raw = match r.get_ref(3)? {
                    ValueRef::Text(b) => std::str::from_utf8(b)?,
                    _ => "",
                };
                let mut metadata = if meta_raw.is_empty() || meta_raw == "{}" {
                    Value::Null
                } else {
                    crate::compat::json::from_str(meta_raw)
                        .ok()
                        .filter(Value::is_object)
                        .unwrap_or(Value::Null)
                };
                if is_assistant && !has_ledger_msg && metadata.is_object() {
                    metadata["message_id"] = Value::String(mid.to_owned());
                    ledgers.entry(sid.to_owned()).or_default().add(&metadata);
                }
                let usage = ledgers.get(sid).and_then(|l| l.messages.get(mid));
                let [input_i, output_i, read_i, write_i] =
                    usage.map_or([0; 4], |u| u.tokens);
                let input = u64::try_from(input_i).unwrap_or(0);
                let output = u64::try_from(output_i).unwrap_or(0);
                let read = u64::try_from(read_i).unwrap_or(0);
                let write = u64::try_from(write_i).unwrap_or(0);
                let total = input.saturating_add(output);
                if input > 0 || output > 0 || read > 0 || write > 0 {
                    let model = usage
                        .and_then(|u| u.model.clone())
                        .or_else(|| name(&metadata["model"]))
                        .or_else(|| {
                            is_assistant
                                .then(|| {
                                    session_models
                                        .get(sid)
                                        .and_then(Clone::clone)
                                })
                                .flatten()
                        });
                    accum.samples.push(MessageUsageSample {
                        model,
                        input_tokens: input,
                        output_tokens: output,
                        cache_read_tokens: read,
                        cache_write_tokens: write,
                        total_tokens: total,
                        cost_usd: None,
                    });
                }
            }
        }

        for &sid in chunk {
            let Some(&session) = session_meta.get(sid) else {
                continue;
            };
            if !session_models.contains_key(sid) {
                by_id.insert(
                    sid.to_owned(),
                    Err(Kind::DeepChat
                        .missing_source(
                            &session.source_path,
                            Some(&session.id),
                            Vec::new(),
                        )
                        .into()),
                );
                continue;
            }
            let ledger = ledgers.get(sid);
            let input_tokens =
                u64::try_from(ledger.map_or(0, |l| l.input)).unwrap_or(0);
            let output_tokens =
                u64::try_from(ledger.map_or(0, |l| l.output)).unwrap_or(0);
            let accum = accums.get(sid);
            let totals = UsageTotals {
                messages: accum.map_or(0, |a| a.messages),
                input_tokens,
                output_tokens,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                total_tokens: input_tokens.saturating_add(output_tokens),
                recorded_cost_usd: None,
            };
            let samples = accum.map_or(&[][..], |a| a.samples.as_slice());
            by_id.insert(
                sid.to_owned(),
                Ok(build_session_usage(totals, samples, &session.model)),
            );
        }
    }

    let mut out = Vec::with_capacity(sessions.len());
    for session in sessions {
        let res = match by_id.get(&session.id) {
            Some(Ok(u)) => Ok(u.clone()),
            Some(Err(e)) => Err(e.to_string().into()),
            None => Err(Kind::DeepChat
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
    if rows(
        connection,
        "SELECT 1 FROM new_sessions WHERE id = ?",
        &[&session.id],
    )?
    .is_empty()
    {
        return Err(Kind::DeepChat
            .missing_source(&session.source_path, Some(&session.id), Vec::new())
            .into());
    }
    let users = details(
        connection,
        "deepchat_user_messages",
        "message_id",
        &session.id,
    )?;
    let blocks = details(
        connection,
        "deepchat_assistant_blocks",
        "block_index",
        &session.id,
    )?;
    let files = details(
        connection,
        "deepchat_user_message_files",
        "ordinal",
        &session.id,
    )?;
    let links = details(
        connection,
        "deepchat_user_message_links",
        "ordinal",
        &session.id,
    )?;
    let mut ledger = Ledger::default();
    if has_table(connection, "deepchat_usage_stats")? {
        for row in rows(
            connection,
            "SELECT message_id, model_id AS model, provider_id AS provider, \
            input_tokens AS inputTokens, output_tokens AS outputTokens, \
            total_tokens AS totalTokens, cached_input_tokens AS \
            cachedInputTokens, cache_write_input_tokens AS \
            cacheWriteInputTokens FROM deepchat_usage_stats WHERE session_id \
            = ? ORDER BY usage_id",
            &[&session.id],
        )? {
            ledger.add(&row);
        }
    }
    let (delegations, delegation_parents) =
        load_live_delegations_for(connection, Some(&session.id))?;
    let header = &session.source_metadata;
    let mut messages = Vec::new();
    for row in rows(
        connection,
        "SELECT * FROM deepchat_messages WHERE session_id = ? ORDER BY order_seq, id",
        &[&session.id],
    )? {
        let id = text(&row["id"]);
        let mut metadata = object(&row["metadata"]);
        let mut message = decode(
            &row,
            &metadata,
            users.get(id).map_or(&[], Vec::as_slice),
            blocks.get(id).map_or(&[], Vec::as_slice),
            files.get(id).map_or(&[], Vec::as_slice),
            links.get(id).map_or(&[], Vec::as_slice),
            &delegations,
        );
        if row["role"] == "assistant" && !ledger.messages.contains_key(id) {
            metadata["message_id"] = row["id"].clone();
            ledger.add(&metadata);
        }
        let usage = ledger.messages.get(id);
        let [input, output, read, write] = usage.map_or([0; 4], |u| u.tokens);
        message.tokens.clone_from(
            json!({
                "input": input,
                "output": output,
                "cache": {"read": read, "write": write}
            })
            .as_object()
            .unwrap(),
        );
        let fallback = if row["role"] == "assistant" {
            header
        } else {
            &Value::Null
        };
        message.model = usage
            .and_then(|u| u.model.clone())
            .or_else(|| name(&metadata["model"]))
            .or_else(|| name(&fallback["model_id"]))
            .map(Value::String);
        message.provider = usage
            .and_then(|u| u.provider.clone())
            .or_else(|| name(&metadata["provider"]))
            .or_else(|| name(&fallback["provider_id"]));
        messages.push(message);
    }
    crate::providers::text::clean_messages(&mut messages);
    let stats = Stats {
        total_cost: serde_json::Number::from_f64(0.0).unwrap(),
        total_input_tokens: ledger.input.into(),
        total_output_tokens: ledger.output.into(),
        message_count: messages.len(),
        ..Default::default()
    };
    let mut data = session.payload(messages, stats);
    data.directory = header["project_dir"].clone();
    data.extra
        .insert("model".into(), header["model_id"].clone());
    let parent_session_id = if name(&header["parent_session_id"]).is_some() {
        header["parent_session_id"].clone()
    } else if let Some(parent) = delegation_parents.get(&session.id) {
        Value::String(parent.clone())
    } else {
        header["parent_session_id"].clone()
    };
    data.extra
        .insert("parent_session_id".into(), parent_session_id);
    Ok(data)
}

fn name(value: &Value) -> Option<String> {
    value.as_str().filter(|v| !v.is_empty()).map(str::to_owned)
}

#[derive(Default)]
struct Usage {
    model: Option<String>,
    provider: Option<String>,
    tokens: [i64; 4],
}

#[derive(Default)]
struct Ledger {
    messages: HashMap<String, Usage>,
    input: i64,
    output: i64,
}

impl Ledger {
    fn add(&mut self, row: &Value) {
        let tokens = tokens(row);
        if tokens.is_none() && !row["totalTokens"].is_number() {
            return;
        }
        let tokens = tokens.unwrap_or_default();
        let [input, output, ..] = tokens;
        self.input = self.input.saturating_add(input);
        self.output = self.output.saturating_add(output);
        let Some(id) = name(&row["message_id"]) else {
            return;
        };
        let usage = self.messages.entry(id).or_default();
        usage.model = name(&row["model"]);
        usage.provider = name(&row["provider"]);
        for (sum, value) in usage.tokens.iter_mut().zip(tokens) {
            *sum = sum.saturating_add(value);
        }
    }
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "Token counts are integral; out-of-range values saturate"
)]
fn count(value: &Value) -> i64 {
    value.as_f64().unwrap_or(0.0) as i64
}

fn tokens(row: &Value) -> Option<[i64; 4]> {
    if !row["inputTokens"].is_number() && !row["outputTokens"].is_number() {
        return None;
    }
    let raw = count(&row["inputTokens"]);
    let input = raw.max(0);
    let read = count(&row["cachedInputTokens"]).max(0);
    let write = count(&row["cacheWriteInputTokens"]).max(0);
    Some([
        input,
        count(&row["outputTokens"]).max(0),
        read.min(input),
        write.min(raw.saturating_sub(read).max(0)),
    ])
}

fn details(
    connection: &Connection,
    table: &str,
    order: &str,
    id: &str,
) -> crate::Result<HashMap<String, Vec<Value>>> {
    let mut grouped: HashMap<String, Vec<Value>> = HashMap::new();
    if has_table(connection, table)? {
        let columns = if table == "deepchat_user_message_files" {
            "detail.message_id, detail.name, detail.path, detail.mime_type, detail.size"
        } else {
            "detail.*"
        };
        for row in rows(
            connection,
            &format!(
                "SELECT {columns} FROM {table} detail JOIN deepchat_messages \
                m ON m.id = detail.message_id WHERE m.session_id = ? ORDER \
                BY detail.message_id, detail.{order}"
            ),
            &[&id],
        )? {
            grouped
                .entry(string(&row["message_id"]))
                .or_default()
                .push(row);
        }
    }
    Ok(grouped)
}

fn object(raw: &Value) -> Value {
    let parsed = parse_json(raw);
    if parsed.is_object() {
        parsed
    } else {
        json!({})
    }
}

fn decode(
    row: &Value,
    metadata: &Value,
    users: &[Value],
    blocks: &[Value],
    files: &[Value],
    links: &[Value],
    delegations: &HashMap<String, String>,
) -> Message {
    let time = integer(&row["created_at"]);
    let role = text(&row["role"]);
    let mut message = Message::new(
        string(&row["id"]),
        if metadata["messageType"] == "compaction" {
            "compaction"
        } else {
            role
        },
        time,
        Vec::new(),
    );
    message.metadata = metadata.as_object().cloned();
    message.extra.insert("status".into(), row["status"].clone());
    if role == "user" {
        let content = parse_json(&row["content"]);
        let raw = if content.is_object() {
            content
        } else {
            json!({"text": text(&content)})
        };
        let body =
            text(users.first().map_or(&raw["text"], |user| &user["text"]));
        let mut labels = vec![body.to_owned()];
        for item in raw["inlineItems"].as_array().into_iter().flatten() {
            if item["type"] != "session" {
                continue;
            }
            let Some(id) = item["sessionId"].as_str() else {
                continue;
            };
            labels.push(match name(&item["title"]) {
                Some(title) => format!("Session: {title} ({id})"),
                None => format!("Session: {id}"),
            });
        }
        let attachments: Vec<&Value> = if users.is_empty() {
            raw["files"].as_array().map_or(&[][..], Vec::as_slice)
        } else {
            files
        }
        .iter()
        .filter(|item| item.is_object())
        .collect();
        labels.extend(attachments.iter().filter_map(|item| {
            name(&item["path"])
                .or_else(|| name(&item["name"]))
                .map(|label| format!("Attachment: {label}"))
        }));
        let links = if users.is_empty() {
            raw.get("links").cloned().unwrap_or(json!([]))
        } else {
            links.iter().map(|link| link["url"].clone()).collect()
        };
        labels.extend(links.as_array().into_iter().flatten().filter_map(name));
        message.parts = labels
            .into_iter()
            .filter(|label| !label.is_empty())
            .map(|label| Part::text(label, time))
            .collect();
        message.extra.insert("links".into(), links);
        message.extra.insert(
            "attachments".into(),
            attachments
                .iter()
                .map(|item| {
                    let mime_type =
                        [&item["mime_type"], &item["mimeType"], &item["type"]]
                            .into_iter()
                            .find(|v| crate::compat::value::truthy(v))
                            .unwrap_or_else(|| &item["type"]);
                    json!({
                        "name": item["name"],
                        "path": item["path"],
                        "mime_type": mime_type,
                        "size": item["size"]
                    })
                })
                .collect(),
        );
        return message;
    }
    let content = if blocks.is_empty() {
        parse_json(&row["content"])
    } else {
        blocks.iter().map(structured_block).collect()
    };
    let mut block_errors = Vec::new();
    let mut parts = Vec::new();
    match &content {
        Value::Array(blocks) => {
            for block in blocks {
                decode_block(
                    block,
                    time,
                    delegations,
                    &mut parts,
                    &mut block_errors,
                );
            }
        }
        Value::String(body) if !body.is_empty() => {
            parts.push(Part::text(body.clone(), time));
        }
        _ => {}
    }
    if !block_errors.is_empty() {
        let meta = message.metadata.get_or_insert_with(serde_json::Map::new);
        let has_existing_error = meta.get("error").is_some_and(|v| match v {
            Value::Null => false,
            Value::Bool(flag) => *flag,
            Value::String(s) => !s.trim().is_empty(),
            Value::Array(items) => !items.is_empty(),
            Value::Object(map) => !map.is_empty(),
            Value::Number(_) => true,
        });
        if !has_existing_error {
            meta.insert("error".into(), Value::String(block_errors.join("\n")));
        }
    }
    if message.role == "assistant" {
        let children: HashSet<&str> = parts
            .iter()
            .filter_map(|part| match part {
                Part::Tool(tool) => tool.subagent_id.as_deref(),
                _ => None,
            })
            .collect();
        if children.len() == 1 {
            message.subagent_id =
                children.into_iter().next().map(str::to_owned);
        }
    }
    message.parts = parts;
    message
}

fn structured_block(row: &Value) -> Value {
    let extra = object(&row["extra_json"]);
    let mut tool = object(&extra["toolCallExtra"]);
    for (source, target) in [
        ("tool_call_id", "id"),
        ("tool_name", "name"),
        ("tool_params", "params"),
        ("tool_response", "response"),
    ] {
        tool[target] = row[source].clone();
    }
    json!({
        "type": row["block_type"],
        "content": row["text_content"],
        "status": row["status"],
        "timestamp": extra
            .get("timestamp")
            .unwrap_or_else(|| &row["updated_at"]),
        "tool_call": tool,
        "image_data": {
            "data": extra["imageData"],
            "mimeType": row["image_mime_type"]
        },
        "action_type": row["action_type"],
        "extra": extra["extra"],
        "raw_extra": extra
    })
}

fn decode_json(value: &Value) -> Value {
    value
        .as_str()
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
        .unwrap_or_else(|| value.clone())
}

fn delegation_child_id(
    output: &Value,
    delegations: &HashMap<String, String>,
) -> Option<String> {
    let delegation = &output["payload"]["value"]["delegation"];
    if let Some(child_id) = delegation["childSessionId"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(child_id.to_owned());
    }
    let delegation_id = delegation["id"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    delegations.get(delegation_id).cloned()
}

fn is_non_inline_uri(raw: &str) -> bool {
    let Some((scheme, _)) = raw.split_once(':') else {
        return false;
    };
    !scheme.is_empty()
        && !scheme.eq_ignore_ascii_case("data")
        && scheme.as_bytes()[0].is_ascii_alphabetic()
        && scheme.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.')
        })
}

fn inline_data_uri(raw: &str) -> Option<(Option<&str>, &str)> {
    let rest = raw
        .get(..5)
        .filter(|prefix| prefix.eq_ignore_ascii_case("data:"))
        .map(|_| &raw[5..])?;
    let (header, b64) = rest.split_once(";base64,")?;
    let b64 = b64.trim();
    if b64.is_empty() {
        return None;
    }
    let mime = header
        .split(';')
        .next()
        .map(str::trim)
        .filter(|m| !m.is_empty());
    Some((mime, b64))
}

fn value_error_text(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        }
        Value::Object(map) => {
            for key in ["error", "message", "detail", "reason", "code"] {
                if let Some(val) = map.get(key)
                    && let Some(text) = value_error_text(val)
                {
                    return Some(text);
                }
            }
            let remaining: serde_json::Map<String, Value> = map
                .iter()
                .filter(|(k, v)| k.as_str() != "timestamp" && !v.is_null())
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            (!remaining.is_empty())
                .then(|| serde_json::to_string(&remaining).unwrap_or_default())
                .filter(|s| !s.is_empty())
        }
        Value::Array(items) if !items.is_empty() => {
            serde_json::to_string(items).ok()
        }
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn error_detail(block: &Value, body: &str) -> String {
    let trimmed = body.trim();
    if !trimmed.is_empty() {
        return trimmed.to_owned();
    }
    for candidate in [&block["error"], &block["extra"], &block["raw_extra"]] {
        if let Some(detail) = value_error_text(candidate) {
            return detail;
        }
    }
    "Unknown error".into()
}

fn decode_block(
    block: &Value,
    fallback: i64,
    delegations: &HashMap<String, String>,
    parts: &mut Vec<Part>,
    block_errors: &mut Vec<String>,
) {
    let time = crate::compat::value::integer_or(&block["timestamp"], fallback);
    let body = text(&block["content"]);
    match text(&block["type"]) {
        "tool_call" => {
            let tool = object(&block["tool_call"]);
            let status = match text(&block["status"]) {
                "success" | "granted" => "completed",
                "error" | "denied" => "error",
                "pending" => "pending",
                "loading" => "running",
                _ => "unknown",
            };
            let tool_name = text(&tool["name"]);
            let input = parse_json(&tool["params"]);
            let output = decode_json(&tool["response"]);
            let subagent_id = (tool_name == "deepchat_subagents"
                && input["operation"].as_str() == Some("spawn"))
            .then(|| delegation_child_id(&output, delegations))
            .flatten();
            let mut state = json!({
                "status": status,
                "input": input,
                "output": output
            });
            if status == "error" {
                if !state["output"].is_null() {
                    state["error"] = state["output"].clone();
                } else if !body.is_empty() {
                    state["error"] = body.into();
                }
            }
            if !tool["mcpResult"].is_null() {
                state["mcp_result"] = tool["mcpResult"].clone();
            }
            let mut part =
                Part::tool(tool_name, text(&tool["id"]), state, time);
            if let Part::Tool(ref mut tool_part) = part {
                tool_part.subagent_id = subagent_id;
            }
            parts.push(part);
            return;
        }
        "plan" => {
            parts.push(Part::Plan(PlanPart {
                input: body.into(),
                output: block["extra"].clone(),
                approval_status: text(&block["status"]).into(),
                time_created: time,
            }));
            return;
        }
        "image" => {
            let image = object(&block["image_data"]);
            let raw = name(&image["data"])
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty());
            let mime = name(&image["mimeType"]);
            if let Some(raw) = raw {
                if let Some((data_mime, b64)) = inline_data_uri(&raw) {
                    if let Some(mime) =
                        mime.or_else(|| data_mime.map(str::to_owned))
                    {
                        parts.push(Part::Image(ImagePart {
                            mime_type: Some(mime),
                            data: b64.into(),
                            time_created: time,
                        }));
                    }
                } else if is_non_inline_uri(&raw) {
                    parts.push(Part::text(format!("Attachment: {raw}"), time));
                } else if !raw
                    .get(..5)
                    .is_some_and(|prefix| prefix.eq_ignore_ascii_case("data:"))
                    && let Some(mime) = mime
                {
                    parts.push(Part::Image(ImagePart {
                        mime_type: Some(mime),
                        data: raw.into(),
                        time_created: time,
                    }));
                }
            }
            if !body.is_empty() {
                parts.push(Part::text(body.into(), time));
            }
            return;
        }
        "error" => {
            let detail = error_detail(block, body);
            let rendered = if detail.starts_with("[Error]") {
                detail.clone()
            } else {
                format!("[Error] {detail}")
            };
            block_errors.push(detail);
            parts.push(Part::text(rendered, time));
            return;
        }
        _ => {}
    }
    if body.is_empty() {
        return;
    }
    parts.push(if block["type"] == "reasoning_content" {
        Part::Reasoning(TextPart {
            text: body.into(),
            time_created: time,
        })
    } else {
        Part::text(body.into(), time)
    });
}
