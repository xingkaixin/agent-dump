use super::*;
use crate::providers::contract::{DiagnosticSink, Discovery, Lookup, Window};
use crate::session::timestamp::Timestamp;
use crate::session::{Message, Part, SessionData, Stats};

struct Reader<F>(F);
impl<F: Fn(&Session) -> crate::Result<String> + Send + Sync> Provider
    for Reader<F>
{
    fn discover(
        &mut self,
        _: Window,
        _: &mut DiagnosticSink<'_>,
    ) -> crate::Result<Discovery> {
        unreachable!()
    }
    fn find(
        &mut self,
        _: &str,
        _: &mut DiagnosticSink<'_>,
    ) -> crate::Result<Lookup> {
        unreachable!()
    }
    fn read(
        &self,
        session: &Session,
        _: bool,
        _: &mut DiagnosticSink<'_>,
    ) -> crate::Result<SessionData> {
        Ok(session.payload(
            vec![Message::new(
                "m".into(),
                "user",
                0,
                vec![Part::text((self.0)(session)?, 0)],
            )],
            Stats::default(),
        ))
    }
    fn source_root(&self) -> &Path {
        Path::new(".")
    }
    fn select_source(&mut self) -> crate::Result<Option<&Path>> {
        Ok(None)
    }
    fn search_roots(
        &self,
    ) -> crate::Result<crate::providers::contract::SearchRoots> {
        Ok(Vec::new())
    }
}

fn info() -> &'static ProviderInfo {
    &crate::providers::registry::for_name("codex").unwrap().info
}
fn session(root: &Path, id: &str, revision: i64) -> Session {
    session_with_title(root, id, "task", revision)
}
fn session_with_title(
    root: &Path,
    id: &str,
    title: &str,
    revision: i64,
) -> Session {
    Session::new(
        id.into(),
        title.into(),
        root.join(id),
        Timestamp::UNIX_EPOCH,
        Timestamp::from_microsecond(revision).unwrap(),
    )
}
fn update(
    index: &mut SearchIndex,
    provider: &dyn Provider,
    sessions: &[Session],
) -> (usize, Vec<String>) {
    index
        .update(info(), provider, sessions, false, &mut Vec::new())
        .unwrap()
}
fn keys(ids: &[&str]) -> HashSet<(String, String)> {
    ids.iter()
        .map(|id| ("codex".into(), (*id).into()))
        .collect()
}
fn search(index: &SearchIndex, text: &str, id: &str) -> Vec<SearchResult> {
    index
        .search(&TextQuery::new(text, Mode::Terms), &keys(&[id]))
        .unwrap()
}
fn assert_equivalent_to_literal(
    index: &SearchIndex,
    query: &TextQuery,
    scope: &HashSet<(String, String)>,
) -> Vec<SearchResult> {
    let indexed = index.search(query, scope).unwrap();
    let fallback = index.literal_search(query, scope).unwrap();
    let indexed_map: HashMap<_, _> = indexed
        .iter()
        .map(|r| ((r.provider.clone(), r.id.clone()), r.snippet.clone()))
        .collect();
    let fallback_map: HashMap<_, _> = fallback
        .iter()
        .map(|r| ((r.provider.clone(), r.id.clone()), r.snippet.clone()))
        .collect();
    assert_eq!(
        indexed_map, fallback_map,
        "indexed search diverged from literal_search for {:?}",
        query.literals
    );
    indexed
}

#[test]
fn case_variants_sqlite_folds_apart_match_like_the_text_query() {
    let directory = tempfile::tempdir().unwrap();
    let mut index =
        SearchIndex::at(&directory.path().join("index.db")).unwrap();
    let body = "ᲐᲑᲒᲓ ᏣᎳᎩ 𞤀𞤁𞤂 ᲀᲁᲂ ﬆab ſun \u{212a}elvin Σigma";
    let reader = Reader(move |_: &Session| Ok(body.into()));
    update(&mut index, &reader, &[session(directory.path(), "s", 0)]);
    for text in [
        "აბგდ",
        "ꮳꮃꭹ",
        "𞤢𞤣𞤤",
        "ВДО",
        "вдо",
        "ﬅab",
        "SUN",
        "kelvin",
        "ςigma",
    ] {
        let query = TextQuery::new(text, Mode::Terms);
        assert!(
            matches!(search_plan(&query), SearchPlan::Trigram(_)),
            "{text}"
        );
        assert!(query.find(&[body]).is_some(), "{text}");
        let hits = assert_equivalent_to_literal(&index, &query, &keys(&["s"]));
        assert_eq!(hits.len(), 1, "{text}");
    }
}

#[test]
fn dotted_and_dotless_i_route_through_trigram_and_preserve_raw_snippets() {
    let directory = tempfile::tempdir().unwrap();
    let mut index =
        SearchIndex::at(&directory.path().join("index.db")).unwrap();
    let bodies: HashMap<&str, &str> = HashMap::from([
        ("lower", "istanbul migration pipeline"),
        ("upper", "ISTANBUL MIGRATION PIPELINE"),
        ("dotted", "İstanbul mİgration pİpeline"),
        ("dotless", "ıstanbul mıgration pıpeline"),
        ("miss", "quartz basalt granite"),
    ]);
    let sessions: Vec<_> = bodies
        .keys()
        .map(|id| session(directory.path(), id, 0))
        .collect();
    let reader = Reader(move |s: &Session| Ok(bodies[s.id.as_str()].into()));
    update(&mut index, &reader, &sessions);
    let scope = keys(&["lower", "upper", "dotted", "dotless", "miss"]);
    for text in ["istanbul", "ISTANBUL", "İstanbul", "ıstanbul", "migration"]
    {
        let query = TextQuery::new(text, Mode::Terms);
        assert!(
            matches!(search_plan(&query), SearchPlan::Trigram(_)),
            "{text}"
        );
        let hits = assert_equivalent_to_literal(&index, &query, &scope);
        assert_eq!(hits.len(), 4, "{text}");
        let dotted = hits.iter().find(|h| h.id == "dotted").unwrap();
        assert!(
            dotted.snippet.contains("**İstanbul**")
                || dotted.snippet.contains("**mİgration**"),
            "raw text should be preserved in snippet: {}",
            dotted.snippet
        );
    }
}

#[test]
fn every_cased_unicode_char_folds_equivalently_to_regex_in_trigram() {
    let connection = Connection::open_in_memory().unwrap();
    connection
        .execute_batch(
            "CREATE VIRTUAL TABLE t USING fts5(body, content='', \
             contentless_delete=1, detail=column, tokenize='ascii');",
        )
        .unwrap();
    let mut scratch = TrigramScratch::default();
    let mut samples = Vec::new();
    let mut rowid = 1_i64;
    let mut insert = connection
        .prepare("INSERT INTO t (rowid, body) VALUES (?, ?)")
        .unwrap();
    for c in '\0'..=char::MAX {
        let mut lower = c.to_lowercase();
        let l = match (lower.next(), lower.next()) {
            (Some(x), None) if x != c => Some(x),
            _ => None,
        };
        let mut upper = c.to_uppercase();
        let u = match (upper.next(), upper.next()) {
            (Some(x), None) if x != c => Some(x),
            _ => None,
        };
        let partner = match c {
            'İ' | 'ı' => Some('i'),
            _ => l.or(u),
        };
        let Some(other) = partner else {
            continue;
        };
        let query =
            TextQuery::new(&format!("{other}{other}{other}"), Mode::Terms);
        let doc = format!("{c}{c}{c}");
        if query.find(&[&doc]).is_none() {
            continue;
        }
        let encoded = scratch.encode(&doc);
        insert.execute(params![rowid, encoded]).unwrap();
        samples.push((rowid, c, other));
        rowid += 1;
    }
    let mut lookup = connection
        .prepare("SELECT 1 FROM t WHERE t MATCH ? AND rowid = ?")
        .unwrap();
    for (id, c, other) in samples {
        let needle = format!("{other}{other}{other}");
        let mut tokens = Vec::new();
        push_trigram_query_tokens(&needle, &mut tokens);
        let expr = tokens.join(" ");
        let matched: Option<i64> = lookup
            .query_row(params![expr, id], |r| r.get(0))
            .optional()
            .unwrap();
        assert!(
            matched.is_some(),
            "trigram missed case pair U+{:04X} vs U+{:04X}",
            u32::from(c),
            u32::from(other)
        );
    }
}

#[test]
fn mixed_cjk_latin_and_short_terms_route_and_match_equivalently() {
    let directory = tempfile::tempdir().unwrap();
    let mut index =
        SearchIndex::at(&directory.path().join("index.db")).unwrap();
    let sessions = vec![
        session_with_title(directory.path(), "both", "迁移指南", 0),
        session_with_title(directory.path(), "cjk_only", "迁移指南", 0),
        session_with_title(directory.path(), "latin_only", "guide", 0),
        session_with_title(directory.path(), "short_miss", "迁移指南", 0),
        session_with_title(directory.path(), "intra", "修复bug 中a", 0),
    ];
    let reader = Reader(|s: &Session| {
        Ok(match s.id.as_str() {
            "both" => "go migration middleware pipeline".into(),
            "cjk_only" => "只有中文 go".into(),
            "latin_only" => "go migration middleware".into(),
            "short_miss" => "rust migration middleware".into(),
            "intra" => "前缀修复BUG后缀 前缀中A后缀".into(),
            _ => unreachable!(),
        })
    });
    update(&mut index, &reader, &sessions);
    let scope =
        keys(&["both", "cjk_only", "latin_only", "short_miss", "intra"]);

    let mixed = TextQuery::new("迁移 migration", Mode::Terms);
    assert!(matches!(search_plan(&mixed), SearchPlan::Both { .. }));
    let hits = assert_equivalent_to_literal(&index, &mixed, &scope);
    let ids: HashSet<_> = hits.iter().map(|h| h.id.as_str()).collect();
    assert_eq!(ids, HashSet::from(["both", "short_miss"]));

    let mixed_short = TextQuery::new("迁移 migration go", Mode::Terms);
    assert!(matches!(search_plan(&mixed_short), SearchPlan::Both { .. }));
    let hits = assert_equivalent_to_literal(&index, &mixed_short, &scope);
    assert_eq!(
        hits.iter().map(|h| h.id.as_str()).collect::<Vec<_>>(),
        vec!["both"]
    );

    let latin_short = TextQuery::new("middleware go", Mode::Terms);
    assert!(matches!(search_plan(&latin_short), SearchPlan::Trigram(_)));
    let hits = assert_equivalent_to_literal(&index, &latin_short, &scope);
    let ids: HashSet<_> = hits.iter().map(|h| h.id.as_str()).collect();
    assert_eq!(ids, HashSet::from(["both", "latin_only"]));

    let cjk_short = TextQuery::new("迁移 go", Mode::Terms);
    assert!(matches!(search_plan(&cjk_short), SearchPlan::Cjk(_)));
    let hits = assert_equivalent_to_literal(&index, &cjk_short, &scope);
    let ids: HashSet<_> = hits.iter().map(|h| h.id.as_str()).collect();
    assert_eq!(ids, HashSet::from(["both", "cjk_only"]));

    let intra_long = TextQuery::new("修复bug", Mode::Terms);
    assert!(matches!(search_plan(&intra_long), SearchPlan::Trigram(_)));
    let hits = assert_equivalent_to_literal(&index, &intra_long, &scope);
    assert_eq!(
        hits.iter().map(|h| h.id.as_str()).collect::<Vec<_>>(),
        vec!["intra"]
    );

    let intra_short = TextQuery::new("中a", Mode::Terms);
    assert!(matches!(search_plan(&intra_short), SearchPlan::Cjk(_)));
    let hits = assert_equivalent_to_literal(&index, &intra_short, &scope);
    assert_eq!(
        hits.iter().map(|h| h.id.as_str()).collect::<Vec<_>>(),
        vec!["intra"]
    );

    let short_only = TextQuery::new("go", Mode::Terms);
    assert!(matches!(search_plan(&short_only), SearchPlan::Fallback));
    let hits = assert_equivalent_to_literal(&index, &short_only, &scope);
    let ids: HashSet<_> = hits.iter().map(|h| h.id.as_str()).collect();
    assert_eq!(ids, HashSet::from(["both", "cjk_only", "latin_only"]));
}

#[test]
fn bm25_ranking_is_preserved_for_i_terms_and_mixed_queries() {
    let directory = tempfile::tempdir().unwrap();
    let mut index =
        SearchIndex::at(&directory.path().join("index.db")).unwrap();
    let filler = "padding words without target ".repeat(40);
    let sessions = vec![
        session(directory.path(), "low", 1),
        session(directory.path(), "high", 1),
        session(directory.path(), "other", 1),
    ];
    let reader = Reader(move |s: &Session| {
        Ok(match s.id.as_str() {
            "low" => format!("{filler} migration 迁移"),
            "high" => "migration migration migration 迁移 迁移 迁移".into(),
            "other" => filler.clone(),
            _ => unreachable!(),
        })
    });
    update(&mut index, &reader, &sessions);
    let scope = keys(&["low", "high", "other"]);

    let latin_hits = index
        .search(&TextQuery::new("migration", Mode::Terms), &scope)
        .unwrap();
    assert_eq!(
        latin_hits.iter().map(|h| h.id.as_str()).collect::<Vec<_>>(),
        vec!["high", "low"]
    );
    assert!(latin_hits[0].rank > latin_hits[1].rank);
    assert!(latin_hits[1].rank > 0.0);

    let mixed_hits = index
        .search(&TextQuery::new("迁移 migration", Mode::Terms), &scope)
        .unwrap();
    assert_eq!(
        mixed_hits.iter().map(|h| h.id.as_str()).collect::<Vec<_>>(),
        vec!["high", "low"]
    );
    assert!(mixed_hits[0].rank > mixed_hits[1].rank);
    assert!(mixed_hits[1].rank > 0.0);

    let scoped_low = index
        .search(
            &TextQuery::new("迁移 migration", Mode::Terms),
            &keys(&["low"]),
        )
        .unwrap();
    assert_eq!(scoped_low.len(), 1);
    assert!((scoped_low[0].rank - mixed_hits[1].rank).abs() < 1e-9);
}

#[test]
fn schema_v4_v5_and_v6_migrate_cleanly_to_v7_wal() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("index.db");
    {
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE index_state (
                fts_rowid INTEGER PRIMARY KEY AUTOINCREMENT,
                agent TEXT NOT NULL, session_id TEXT NOT NULL,
                source_path TEXT NOT NULL, updated_signature TEXT NOT NULL,
                indexed_at REAL NOT NULL, last_seen_at REAL NOT NULL,
                session_updated_at REAL NOT NULL, session_created_at REAL NOT NULL,
                UNIQUE (agent, session_id));
            CREATE VIRTUAL TABLE sessions_fts USING fts5(
                agent_name UNINDEXED, session_id UNINDEXED, title, content,
                content='', contentless_delete=1,
                tokenize='unicode61 remove_diacritics 1');
            CREATE VIRTUAL TABLE sessions_fts_trigram USING fts5(
                agent_name UNINDEXED, session_id UNINDEXED, title, content,
                tokenize='trigram');
            INSERT INTO index_state VALUES
                (1, 'codex', 'legacy', '/tmp/a', 'sig', 1.0, 1.0, 1.0, 1.0);
            INSERT INTO sessions_fts_trigram(rowid, agent_name, session_id, title, content)
                VALUES (1, 'codex', 'legacy', 'old', 'legacy body');
            PRAGMA user_version = 4;",
        )
        .unwrap();
    }

    let mut index = SearchIndex::at(&path).unwrap();
    let version: i64 = index
        .connection
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    let mode: String = index
        .connection
        .query_row("PRAGMA journal_mode", [], |r| r.get(0))
        .unwrap();
    let count: i64 = index
        .connection
        .query_row("SELECT COUNT(*) FROM index_state", [], |r| r.get(0))
        .unwrap();
    assert_eq!(version, 7);
    assert_eq!(mode.to_lowercase(), "wal");
    assert_eq!(count, 0);

    let reader = Reader(|_: &Session| Ok("migrated migration content".into()));
    let (added, failed) =
        update(&mut index, &reader, &[session(directory.path(), "s", 1)]);
    assert_eq!(added, 1);
    assert!(failed.is_empty());
    assert_eq!(search(&index, "migration", "s").len(), 1);

    // Simulate a v5 database missing session_facets and verify clean rebuild.
    let v5_path = directory.path().join("v5.db");
    {
        let conn = Connection::open(&v5_path).unwrap();
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
            CREATE TABLE index_state (
                fts_rowid INTEGER PRIMARY KEY AUTOINCREMENT,
                agent TEXT NOT NULL, session_id TEXT NOT NULL,
                source_path TEXT NOT NULL, updated_signature TEXT NOT NULL,
                content_hash BLOB NOT NULL, indexed_at REAL NOT NULL,
                last_seen_at REAL NOT NULL, session_updated_at REAL NOT NULL,
                session_created_at REAL NOT NULL,
                UNIQUE (agent, session_id));
            CREATE TABLE session_content (
                fts_rowid INTEGER PRIMARY KEY,
                title TEXT NOT NULL, content TEXT NOT NULL);
            CREATE TABLE index_meta (
                key TEXT PRIMARY KEY, value REAL NOT NULL);
            CREATE VIRTUAL TABLE sessions_fts USING fts5(
                agent_name UNINDEXED, session_id UNINDEXED, title, content,
                content='', contentless_delete=1,
                tokenize='unicode61 remove_diacritics 1');
            CREATE VIRTUAL TABLE sessions_fts_trigram USING fts5(
                agent_name UNINDEXED, session_id UNINDEXED, title, content,
                content='', contentless_delete=1,
                tokenize='trigram');
            PRAGMA user_version = 5;",
        )
        .unwrap();
    }
    let upgraded_v5 = SearchIndex::at(&v5_path).unwrap();
    let upgraded_v5_version: i64 = upgraded_v5
        .connection
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(upgraded_v5_version, 7);
    let facet_count: i64 = upgraded_v5
        .connection
        .query_row("SELECT COUNT(*) FROM session_facets", [], |r| r.get(0))
        .unwrap();
    assert_eq!(facet_count, 0);

    // Simulate a v6 database without content_bytes and old FTS tokenizers.
    let v6_path = directory.path().join("v6.db");
    {
        let conn = Connection::open(&v6_path).unwrap();
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
            CREATE TABLE index_state (
                fts_rowid INTEGER PRIMARY KEY AUTOINCREMENT,
                agent TEXT NOT NULL, session_id TEXT NOT NULL,
                source_path TEXT NOT NULL, updated_signature TEXT NOT NULL,
                content_hash BLOB NOT NULL, indexed_at REAL NOT NULL,
                last_seen_at REAL NOT NULL, session_updated_at REAL NOT NULL,
                session_created_at REAL NOT NULL,
                UNIQUE (agent, session_id));
            CREATE TABLE session_content (
                fts_rowid INTEGER PRIMARY KEY,
                title TEXT NOT NULL, content TEXT NOT NULL);
            CREATE TABLE session_facets (
                fts_rowid INTEGER PRIMARY KEY,
                has_error INTEGER NOT NULL, has_subagent INTEGER NOT NULL,
                files_json TEXT NOT NULL, models_json TEXT NOT NULL);
            CREATE TABLE index_meta (
                key TEXT PRIMARY KEY, value REAL NOT NULL);
            CREATE VIRTUAL TABLE sessions_fts USING fts5(
                agent_name UNINDEXED, session_id UNINDEXED, title, content,
                content='', contentless_delete=1,
                tokenize='unicode61 remove_diacritics 1');
            CREATE VIRTUAL TABLE sessions_fts_trigram USING fts5(
                agent_name UNINDEXED, session_id UNINDEXED, title, content,
                content='', contentless_delete=1,
                tokenize='trigram');
            INSERT INTO index_state VALUES
                (1, 'codex', 'legacy6', '/tmp/a', 'sig', X'00', 1.0, 1.0, 1.0, 1.0);
            PRAGMA user_version = 6;",
        )
        .unwrap();
    }
    let mut upgraded_v6 = SearchIndex::at(&v6_path).unwrap();
    let upgraded_v6_version: i64 = upgraded_v6
        .connection
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    let v6_remaining: i64 = upgraded_v6
        .connection
        .query_row("SELECT COUNT(*) FROM index_state", [], |r| r.get(0))
        .unwrap();
    assert_eq!(upgraded_v6_version, 7);
    assert_eq!(v6_remaining, 0);
    assert!(schema_valid(&upgraded_v6.connection).unwrap());
    let (added_v6, failed_v6) = update(
        &mut upgraded_v6,
        &reader,
        &[session(directory.path(), "s", 1)],
    );
    assert_eq!(added_v6, 1);
    assert!(failed_v6.is_empty());
    assert_eq!(search(&upgraded_v6, "migration", "s").len(), 1);
}

#[test]
fn large_and_small_dedup_encoders_produce_identical_token_sets() {
    let mut trigram = TrigramScratch::default();
    let mut cjk = CjkScratch::default();

    assert!(cjk.encode("pure ascii text 12345").is_empty());
    assert!(
        cjk.encode(&"pure ascii text 12345 ".repeat(1000))
            .is_empty()
    );

    let unit = "Alpha İstanbul 迁移指南 修复BUG a/b:c \"quoted\" \t\n";
    let large = unit.repeat(600);
    assert!(large.len() >= LARGE_TEXT_THRESHOLD);

    let small_tri: HashSet<String> = trigram
        .encode_small(&large)
        .split_whitespace()
        .map(str::to_owned)
        .collect();
    let large_tri: HashSet<String> = trigram
        .encode_large(&large)
        .split_whitespace()
        .map(str::to_owned)
        .collect();
    assert_eq!(small_tri, large_tri);

    // Ensure scratch bitset is cleanly cleared between calls.
    let second_large = "unique_marker_xyz ".repeat(1100);
    let second_tri: HashSet<String> = trigram
        .encode(&second_large)
        .split_whitespace()
        .map(str::to_owned)
        .collect();
    let second_expected: HashSet<String> = trigram
        .encode_small(&second_large)
        .split_whitespace()
        .map(str::to_owned)
        .collect();
    assert_eq!(second_tri, second_expected);

    let small_cjk: HashSet<String> = cjk
        .encode_small(&large)
        .split_whitespace()
        .map(str::to_owned)
        .collect();
    let large_cjk: HashSet<String> = cjk
        .encode_large(&large)
        .split_whitespace()
        .map(str::to_owned)
        .collect();
    assert_eq!(small_cjk, large_cjk);
}

#[test]
fn unchanged_content_skips_fts_rewrite_via_content_hash() {
    let directory = tempfile::tempdir().unwrap();
    let mut index =
        SearchIndex::at(&directory.path().join("index.db")).unwrap();
    let body = std::sync::Mutex::new("stable migration text".to_string());
    let reader = Reader(|_: &Session| Ok(body.lock().unwrap().clone()));
    update(&mut index, &reader, &[session(directory.path(), "s", 1)]);

    let (rowid, stored_hash): (i64, Vec<u8>) = index
        .connection
        .query_row(
            "SELECT fts_rowid, content_hash FROM index_state WHERE session_id = 's'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(stored_hash, content_hash("task", "stable migration text"));

    index
        .connection
        .execute_batch(
            "CREATE TEMP TABLE rewrite_log (n INTEGER);
             CREATE TEMP TRIGGER track_rewrite BEFORE DELETE ON session_content
             BEGIN INSERT INTO rewrite_log VALUES (1); END;",
        )
        .unwrap();

    update(&mut index, &reader, &[session(directory.path(), "s", 2)]);
    let rewrites: i64 = index
        .connection
        .query_row("SELECT COUNT(*) FROM rewrite_log", [], |r| r.get(0))
        .unwrap();
    let rowid_after: i64 = index
        .connection
        .query_row(
            "SELECT fts_rowid FROM index_state WHERE session_id = 's'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(rewrites, 0);
    assert_eq!(rowid_after, rowid);
    assert_eq!(search(&index, "migration", "s").len(), 1);

    *body.lock().unwrap() = "updated quartz text".into();
    update(&mut index, &reader, &[session(directory.path(), "s", 3)]);
    let rewrites: i64 = index
        .connection
        .query_row("SELECT COUNT(*) FROM rewrite_log", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rewrites, 1);
    assert!(search(&index, "migration", "s").is_empty());
    assert_eq!(search(&index, "quartz", "s").len(), 1);
}

#[test]
fn warm_open_update_and_search_take_no_write_lock_and_throttle_expiry() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("index.db");
    let reader = Reader(|_: &Session| Ok("concurrent migration search".into()));
    let sessions = [session(directory.path(), "s", 1)];
    {
        let mut index = SearchIndex::at(&path).unwrap();
        update(&mut index, &reader, &sessions);
    }

    let writer = Connection::open(&path).unwrap();
    writer.execute_batch("BEGIN IMMEDIATE;").unwrap();
    {
        let mut warm = SearchIndex::at(&path).unwrap();
        let (added, failed) = update(&mut warm, &reader, &sessions);
        assert_eq!(added, 0);
        assert!(failed.is_empty());
        assert_eq!(search(&warm, "migration", "s").len(), 1);
    }
    writer.execute_batch("ROLLBACK;").unwrap();

    writer
        .execute(
            "UPDATE index_state SET last_seen_at = ? WHERE session_id = 's'",
            [31.0f64.mul_add(-DAY_SECONDS, now())],
        )
        .unwrap();
    {
        let throttled = SearchIndex::at(&path).unwrap();
        assert_eq!(search(&throttled, "migration", "s").len(), 1);
    }

    writer
        .execute(
            "UPDATE index_meta SET value = ? WHERE key = 'last_cleanup_at'",
            [now() - DAY_SECONDS - 60.0],
        )
        .unwrap();
    drop(writer);
    let cleaned = SearchIndex::at(&path).unwrap();
    let remaining: i64 = cleaned
        .connection
        .query_row("SELECT COUNT(*) FROM index_state", [], |r| r.get(0))
        .unwrap();
    let content_remaining: i64 = cleaned
        .connection
        .query_row("SELECT COUNT(*) FROM session_content", [], |r| r.get(0))
        .unwrap();
    let facets_remaining: i64 = cleaned
        .connection
        .query_row("SELECT COUNT(*) FROM session_facets", [], |r| r.get(0))
        .unwrap();
    assert_eq!(remaining, 0);
    assert_eq!(content_remaining, 0);
    assert_eq!(facets_remaining, 0);
}

#[test]
fn cjk_bm25_ranks_shorter_document_ahead_of_longer_non_cjk_padding() {
    let directory = tempfile::tempdir().unwrap();
    let mut index =
        SearchIndex::at(&directory.path().join("index.db")).unwrap();
    let filler = "padding english tokens without target ".repeat(60);
    let sessions = vec![
        session_with_title(directory.path(), "long", "note", 2),
        session_with_title(directory.path(), "short", "note", 1),
        session_with_title(directory.path(), "other", "note", 1),
    ];
    let reader = Reader(move |s: &Session| {
        Ok(match s.id.as_str() {
            "long" => format!("{filler} 中国"),
            "short" => "中国".into(),
            "other" => filler.clone(),
            _ => unreachable!(),
        })
    });
    update(&mut index, &reader, &sessions);
    let hits = index
        .search(
            &TextQuery::new("中国", Mode::Terms),
            &keys(&["long", "short", "other"]),
        )
        .unwrap();
    assert_eq!(
        hits.iter().map(|h| h.id.as_str()).collect::<Vec<_>>(),
        vec!["short", "long"]
    );
    assert!(hits[0].rank > hits[1].rank);
}

#[test]
fn cold_index_handles_duplicate_session_ids_in_discovery_order() {
    let directory = tempfile::tempdir().unwrap();
    let mut index =
        SearchIndex::at(&directory.path().join("index.db")).unwrap();
    let first = session_with_title(directory.path(), "dup", "first", 1);
    let second = session_with_title(directory.path(), "dup", "second", 2);
    let reader = Reader(|s: &Session| Ok(format!("body {}", s.title)));
    let (added, failed) = update(&mut index, &reader, &[first, second]);
    assert_eq!(added, 2);
    assert!(failed.is_empty());
    let hits = search(&index, "second", "dup");
    assert_eq!(hits.len(), 1);
    assert!(search(&index, "first", "dup").is_empty());
}

#[test]
fn update_returns_error_without_hanging_when_write_lock_times_out() {
    let directory = tempfile::tempdir().unwrap();
    let db_path = directory.path().join("index.db");
    let mut index = SearchIndex::at(&db_path).unwrap();
    index
        .connection
        .busy_timeout(std::time::Duration::from_millis(50))
        .unwrap();
    let mut sessions = Vec::new();
    for i in 0..12 {
        let id = format!("s{i}");
        let file = directory.path().join(&id);
        let size = if i < 2 { 18 << 20 } else { 1 << 20 };
        std::fs::File::create(&file).unwrap().set_len(size).unwrap();
        sessions.push(session(directory.path(), &id, 1));
    }
    let blocker = Connection::open(&db_path).unwrap();
    blocker.execute_batch("BEGIN IMMEDIATE;").unwrap();
    let reader = Reader(|_: &Session| Ok("lock timeout body".into()));
    let result =
        index.update(info(), &reader, &sessions, false, &mut Vec::new());
    blocker.execute_batch("ROLLBACK;").unwrap();
    assert!(result.is_err());
}

struct DataReader<F>(F);
impl<F: Fn(&Session) -> crate::Result<SessionData> + Send + Sync> Provider
    for DataReader<F>
{
    fn discover(
        &mut self,
        _: Window,
        _: &mut DiagnosticSink<'_>,
    ) -> crate::Result<Discovery> {
        unreachable!()
    }
    fn find(
        &mut self,
        _: &str,
        _: &mut DiagnosticSink<'_>,
    ) -> crate::Result<Lookup> {
        unreachable!()
    }
    fn read(
        &self,
        session: &Session,
        _: bool,
        _: &mut DiagnosticSink<'_>,
    ) -> crate::Result<SessionData> {
        (self.0)(session)
    }
    fn source_root(&self) -> &Path {
        Path::new(".")
    }
    fn select_source(&mut self) -> crate::Result<Option<&Path>> {
        Ok(None)
    }
    fn search_roots(
        &self,
    ) -> crate::Result<crate::providers::contract::SearchRoots> {
        Ok(Vec::new())
    }
}

#[test]
fn indexed_facet_filters_match_in_memory_facets_across_dimensions() {
    use serde_json::json;

    let directory = tempfile::tempdir().unwrap();
    let mut index =
        SearchIndex::at(&directory.path().join("index.db")).unwrap();

    let mut s_err = session(directory.path(), "err_sub", 1);
    s_err.model = "claude-sonnet-4".into();
    let mut s_clean = session(directory.path(), "clean_gpt", 1);
    s_clean.subtargets = vec!["child-target".into()];
    let s_plain = session(directory.path(), "plain", 1);

    let sessions = vec![s_err, s_clean, s_plain];
    let build = |s: &Session| -> SessionData {
        match s.id.as_str() {
            "err_sub" => {
                let mut m = Message::new(
                    "m1".into(),
                    "assistant",
                    1,
                    vec![
                        Part::text("shared needle".into(), 1),
                        Part::tool(
                            "edit",
                            "c1",
                            json!({
                                "status": "error",
                                "input": {"file_path": "C:\\Repo\\src\\Auth.rs"},
                                "error": "edit failed"
                            }),
                            1,
                        ),
                    ],
                );
                m.subagent_id = Some("sub-1".into());
                s.payload(vec![m], Stats::default())
            }
            "clean_gpt" => {
                let mut m = Message::new(
                    "m1".into(),
                    "assistant",
                    1,
                    vec![
                        Part::text("shared needle".into(), 1),
                        Part::tool(
                            "read",
                            "c1",
                            json!({
                                "status": "completed",
                                "input": {"path": "docs/guide.md"}
                            }),
                            1,
                        ),
                    ],
                );
                m.model = Some(json!("gpt-5-codex"));
                s.payload(vec![m], Stats::default())
            }
            "plain" => s.payload(
                vec![Message::new(
                    "m1".into(),
                    "user",
                    1,
                    vec![Part::text("shared needle".into(), 1)],
                )],
                Stats::default(),
            ),
            _ => unreachable!(),
        }
    };
    let reader = DataReader(move |s: &Session| Ok(build(s)));
    update(&mut index, &reader, &sessions);

    let scope = keys(&["err_sub", "clean_gpt", "plain"]);
    for (raw, expected_ids) in [
        ("file:src/auth.rs", &["err_sub"][..]),
        ("file:'src\\AUTH.rs'", &["err_sub"][..]),
        ("file:auth.rs,guide.md", &["err_sub", "clean_gpt"][..]),
        ("has:error", &["err_sub"][..]),
        ("has:subagent", &["err_sub", "clean_gpt"][..]),
        ("has:error has:subagent", &["err_sub"][..]),
        ("model:sonnet", &["err_sub"][..]),
        ("model:gpt-5", &["clean_gpt"][..]),
        ("model:sonnet,gpt-5", &["err_sub", "clean_gpt"][..]),
        ("file:guide.md has:subagent model:codex", &["clean_gpt"][..]),
        ("file:guide.md has:error", &[][..]),
    ] {
        let query = Query::parse(raw, false).unwrap();
        let indexed_hits = index.filter_facets(&query, &scope).unwrap();
        let expected: HashSet<(String, String)> = sessions
            .iter()
            .filter(|s| {
                let data = build(s);
                let facets = SessionFacets::extract("codex", s, &data);
                query.matches_facets(&facets)
            })
            .map(|s| ("codex".into(), s.id.clone()))
            .collect();
        assert_eq!(indexed_hits, expected, "mismatch for query: {raw}");
        assert_eq!(
            indexed_hits,
            keys(expected_ids),
            "unexpected hits for query: {raw}"
        );
    }
}

#[test]
fn clear_many_full_and_partial_keep_tables_and_fts_consistent() {
    let directory = tempfile::tempdir().unwrap();
    let mut index =
        SearchIndex::at(&directory.path().join("index.db")).unwrap();
    let claude_info = &crate::providers::registry::for_name("claudecode")
        .unwrap()
        .info;

    let codex_sessions: Vec<_> = (0..50)
        .map(|i| session(directory.path(), &format!("cx-{i:03}"), 1))
        .collect();
    let claude_sessions: Vec<_> = (0..20)
        .map(|i| session(directory.path(), &format!("cc-{i:03}"), 1))
        .collect();
    let codex_reader =
        Reader(|s: &Session| Ok(format!("codexonly 仅限甲 {}", s.id)));
    let claude_reader =
        Reader(|s: &Session| Ok(format!("claudeonly 仅限乙 {}", s.id)));

    update(&mut index, &codex_reader, &codex_sessions);
    index
        .update(
            claude_info,
            &claude_reader,
            &claude_sessions,
            false,
            &mut Vec::new(),
        )
        .unwrap();

    // Partial clear exceeding BULK_DELETE_THRESHOLD triggers bulk rebuild.
    index.clear_many(&["codex"]).unwrap();

    for table in ["index_state", "session_content", "session_facets"] {
        let count: i64 = index
            .connection
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(count, 20, "table {table}");
    }
    let all_scope: HashSet<(String, String)> = codex_sessions
        .iter()
        .map(|s| ("codex".into(), s.id.clone()))
        .chain(
            claude_sessions
                .iter()
                .map(|s| ("claudecode".into(), s.id.clone())),
        )
        .collect();
    assert!(
        index
            .search(&TextQuery::new("codexonly", Mode::Terms), &all_scope)
            .unwrap()
            .is_empty()
    );
    assert!(
        index
            .search(&TextQuery::new("仅限甲", Mode::Terms), &all_scope)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        index
            .search(&TextQuery::new("claudeonly", Mode::Terms), &all_scope)
            .unwrap()
            .len(),
        20
    );
    assert_eq!(
        index
            .search(&TextQuery::new("仅限乙", Mode::Terms), &all_scope)
            .unwrap()
            .len(),
        20
    );

    // Small partial clear (2 rows while 20 survive) exercises row-by-row path.
    let small_codex = vec![
        session(directory.path(), "cx-small-1", 1),
        session(directory.path(), "cx-small-2", 1),
    ];
    update(&mut index, &codex_reader, &small_codex);
    index.clear_many(&["codex"]).unwrap();
    let after_small: i64 = index
        .connection
        .query_row("SELECT COUNT(*) FROM index_state", [], |r| r.get(0))
        .unwrap();
    assert_eq!(after_small, 20);
    assert_eq!(
        index
            .search(&TextQuery::new("claudeonly", Mode::Terms), &all_scope)
            .unwrap()
            .len(),
        20
    );

    // Full clear wipes all tables via FTS5 delete-all while preserving index_meta.
    index.clear_many(&["claudecode"]).unwrap();
    for table in ["index_state", "session_content", "session_facets"] {
        let count: i64 = index
            .connection
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(count, 0, "table {table} after full clear");
    }
    assert!(last_cleanup_at(&index.connection).unwrap().is_some());
    assert!(
        index
            .search(&TextQuery::new("claudeonly", Mode::Terms), &all_scope)
            .unwrap()
            .is_empty()
    );

    // Re-inserting after delete-all indexes and searches normally.
    update(&mut index, &codex_reader, &codex_sessions[..3]);
    assert_eq!(
        index
            .search(&TextQuery::new("codexonly", Mode::Terms), &all_scope)
            .unwrap()
            .len(),
        3
    );
}

#[test]
fn bulk_expiry_cleanup_rebuilds_surviving_fts_and_handles_full_expiry() {
    let directory = tempfile::tempdir().unwrap();
    let mut index =
        SearchIndex::at(&directory.path().join("index.db")).unwrap();

    let sessions: Vec<_> = (0..60)
        .map(|i| session(directory.path(), &format!("exp-{i:03}"), 1))
        .collect();
    let reader = Reader(|s: &Session| {
        if s.id.as_str() < "exp-040" {
            Ok(format!("stalebody 过期记录 {}", s.id))
        } else {
            Ok(format!("freshbody 有效记录 {}", s.id))
        }
    });
    update(&mut index, &reader, &sessions);

    let current = now();
    let old_ts = 35.0f64.mul_add(-DAY_SECONDS, current);
    index
        .connection
        .execute(
            "UPDATE index_state SET last_seen_at = ? WHERE session_id < 'exp-040'",
            [old_ts],
        )
        .unwrap();

    run_expiry_cleanup(&index.connection, current).unwrap();

    for table in ["index_state", "session_content", "session_facets"] {
        let count: i64 = index
            .connection
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(count, 20, "table {table}");
    }
    let scope: HashSet<(String, String)> = sessions
        .iter()
        .map(|s| ("codex".into(), s.id.clone()))
        .collect();
    assert!(
        index
            .search(&TextQuery::new("stalebody", Mode::Terms), &scope)
            .unwrap()
            .is_empty()
    );
    assert!(
        index
            .search(&TextQuery::new("过期记录", Mode::Terms), &scope)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        index
            .search(&TextQuery::new("freshbody", Mode::Terms), &scope)
            .unwrap()
            .len(),
        20
    );
    assert_eq!(
        index
            .search(&TextQuery::new("有效记录", Mode::Terms), &scope)
            .unwrap()
            .len(),
        20
    );

    // Expire all remaining rows -> triggers clear_all_tables path.
    index
        .connection
        .execute("UPDATE index_state SET last_seen_at = ?", [old_ts])
        .unwrap();
    run_expiry_cleanup(&index.connection, current + 1.0).unwrap();
    for table in ["index_state", "session_content", "session_facets"] {
        let count: i64 = index
            .connection
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(count, 0, "table {table} after full expiry");
    }
    assert!(
        index
            .search(&TextQuery::new("freshbody", Mode::Terms), &scope)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn literal_search_over_64_keys_respects_exact_key_scope() {
    let directory = tempfile::tempdir().unwrap();
    let mut index =
        SearchIndex::at(&directory.path().join("index.db")).unwrap();

    let sessions: Vec<_> = (0..120)
        .map(|i| session(directory.path(), &format!("{i:05}"), 1))
        .collect();
    let reader = Reader(|s: &Session| Ok(format!("zz payload {}", s.id)));
    update(&mut index, &reader, &sessions);

    let scoped: HashSet<(String, String)> = (0..70)
        .map(|i| ("codex".into(), format!("{i:05}")))
        .collect();
    let query = TextQuery::new("zz", Mode::Terms);
    assert!(matches!(search_plan(&query), SearchPlan::Fallback));
    let hits = index.search(&query, &scoped).unwrap();
    let hit_keys: HashSet<_> =
        hits.into_iter().map(|h| (h.provider, h.id)).collect();
    assert_eq!(hit_keys, scoped);
}

#[test]
fn search_with_facets_matches_separate_filter_and_preserves_bm25() {
    let directory = tempfile::tempdir().unwrap();
    let mut index =
        SearchIndex::at(&directory.path().join("index.db")).unwrap();

    let sessions = vec![
        session(directory.path(), "hit-err", 2),
        session(directory.path(), "hit-ok", 1),
        session(directory.path(), "miss-err", 1),
    ];
    let reader = DataReader(|s: &Session| {
        let (body, err, file) = match s.id.as_str() {
            "hit-err" => ("zephyrite zz 中文匹配", true, "src/auth.rs"),
            "hit-ok" => ("zephyrite zz 中文匹配", false, "docs/readme.md"),
            "miss-err" => ("unrelated body", true, "src/auth.rs"),
            _ => unreachable!(),
        };
        let mut state = serde_json::Map::new();
        if err {
            state.insert("status".into(), serde_json::json!("error"));
        }
        state.insert("input".into(), serde_json::json!({ "file_path": file }));
        let msg = Message::new(
            "m1".into(),
            "assistant",
            1,
            vec![
                Part::text(body.into(), 1),
                Part::tool("edit", "c1", serde_json::Value::Object(state), 1),
            ],
        );
        Ok(s.payload(vec![msg], Stats::default()))
    });
    update(&mut index, &reader, &sessions);

    let scope = keys(&["hit-err", "hit-ok", "miss-err"]);
    let facet_query = Query::parse("has:error file:auth.rs", false).unwrap();

    for term in ["zephyrite", "中文", "zephyrite 中文", "zz"] {
        let text = TextQuery::new(term, Mode::Terms);
        let combined = index
            .search_with_facets(&text, &facet_query, &scope)
            .unwrap();
        let filtered_keys = index.filter_facets(&facet_query, &scope).unwrap();
        let separate = index.search(&text, &filtered_keys).unwrap();
        assert_eq!(combined.len(), 1, "term={term}");
        assert_eq!(separate.len(), 1, "term={term}");
        assert_eq!(combined[0].id, separate[0].id, "term={term}");
        assert_eq!(
            combined[0].rank.to_bits(),
            separate[0].rank.to_bits(),
            "rank diverged for term={term}"
        );
    }
}

#[test]
fn estimate_session_bytes_enables_parallel_budget_for_zst_and_zero_size() {
    let zst_2mb =
        estimate_session_bytes(Path::new("/tmp/rollout.jsonl.zst"), 2 << 20, 1);
    assert_eq!(zst_2mb, 10 << 20);
    assert!(zst_2mb < BATCH_BYTES / 4);

    let zst_huge =
        estimate_session_bytes(Path::new("/tmp/huge.jsonl.zst"), 20 << 20, 1);
    assert_eq!(zst_huge, BATCH_BYTES / 4);

    let gz_tiny =
        estimate_session_bytes(Path::new("/tmp/tiny.jsonl.gz"), 100, 1);
    assert_eq!(gz_tiny, 4096);

    let zero_size =
        estimate_session_bytes(Path::new("/tmp/unknown.jsonl.zst"), 0, 1);
    assert_eq!(zero_size, BATCH_BYTES / 4);
    assert!(zero_size < BATCH_BYTES);

    let plain =
        estimate_session_bytes(Path::new("/tmp/plain.jsonl"), 1 << 20, 2);
    assert_eq!(plain, 1 << 20);
}

#[test]
fn top_k_early_stop_matches_full_search_across_modes_and_plans() {
    let directory = tempfile::tempdir().unwrap();
    let mut index =
        SearchIndex::at(&directory.path().join("index.db")).unwrap();

    // Mix short/long bodies, title hits (including trigram false-positive titles),
    // CJK, 2-char fallback literals, ties, and facets.
    let mut sessions = Vec::new();
    let mut bodies: HashMap<String, (String, bool)> = HashMap::new();
    for i in 0..80_i64 {
        let id = format!("s-{i:03}");
        let (title, body, has_error) = match i % 8 {
            0 => (
                "large title hit alpha 中文 zz".to_owned(),
                format!(
                    "alpha 中文 zz {}",
                    "padding ".repeat(600 + usize::try_from(i).unwrap())
                ),
                true,
            ),
            1 => (
                // Shares trigrams of "alpha" (alp/lph/pha) in scrambled order
                // without matching literal "alpha" in title.
                "pha lph alp fake".to_owned(),
                format!("body has alpha 中文 zz {}", "x".repeat(400)),
                false,
            ),
            2 => (
                "plain title".to_owned(),
                format!("short alpha 中文 zz {i}"),
                true,
            ),
            3 => (
                "plain title".to_owned(),
                format!(
                    "alpha 中文 zz {}",
                    "filler ".repeat(20 + usize::try_from(i).unwrap())
                ),
                false,
            ),
            4 => (
                "only zz title".to_owned(),
                format!("zz body {}", "pad ".repeat(100)),
                true,
            ),
            5 => (
                "plain title".to_owned(),
                format!("alpha only {}", "z".repeat(50)),
                false,
            ),
            6 => (
                "plain title".to_owned(),
                format!("中文 only {}", "z".repeat(50)),
                true,
            ),
            _ => (
                "unrelated".to_owned(),
                "nothing relevant here".to_owned(),
                false,
            ),
        };
        let rev = ((i * 29) % 80) * 1_000_000;
        sessions.push(session_with_title(directory.path(), &id, &title, rev));
        bodies.insert(id, (body, has_error));
    }

    let reader = DataReader(move |s: &Session| {
        let (body, err) = &bodies[&s.id];
        let mut parts = vec![Part::text(body.clone(), 1)];
        if *err {
            parts.push(Part::tool(
                "bash",
                "c1",
                serde_json::json!({"status": "error"}),
                1,
            ));
        }
        Ok(s.payload(
            vec![Message::new("m1".into(), "assistant", 1, parts)],
            Stats::default(),
        ))
    });
    update(&mut index, &reader, &sessions);

    let scope: HashSet<(String, String)> = sessions
        .iter()
        .map(|s| ("codex".into(), s.id.clone()))
        .collect();
    let exact_times: HashMap<(&str, &str), (i64, i64)> = sessions
        .iter()
        .map(|s| {
            (
                ("codex", s.id.as_str()),
                (s.updated_at.as_microsecond(), s.created_at.as_microsecond()),
            )
        })
        .collect();

    for mode in [Mode::Terms, Mode::Phrase] {
        for term in ["alpha", "中文", "alpha 中文", "zz"] {
            for with_facet in [false, true] {
                let text = TextQuery::new(term, Mode::Terms);
                let mut base_query = Query {
                    keyword: Some(term.into()),
                    mode,
                    ..Query::default()
                };
                if with_facet {
                    base_query.has.insert(crate::query::HasFlag::Error);
                }
                let mut full = index
                    .search_with_facets_and_times(
                        &text,
                        &base_query,
                        &scope,
                        Some(&exact_times),
                    )
                    .unwrap();
                full.sort_by(|a, b| {
                    let rank_ord = if mode == Mode::Terms {
                        b.rank.total_cmp(&a.rank)
                    } else {
                        std::cmp::Ordering::Equal
                    };
                    let ta = exact_times[&(a.provider.as_str(), a.id.as_str())];
                    let tb = exact_times[&(b.provider.as_str(), b.id.as_str())];
                    rank_ord
                        .then_with(|| tb.0.cmp(&ta.0))
                        .then_with(|| tb.1.cmp(&ta.1))
                        .then_with(|| a.provider.cmp(&b.provider))
                        .then_with(|| a.id.cmp(&b.id))
                });
                let mut limited_query = base_query.clone();
                limited_query.limit = Some(5);
                let limited = index
                    .search_with_facets_and_times(
                        &text,
                        &limited_query,
                        &scope,
                        Some(&exact_times),
                    )
                    .unwrap();
                let expected = &full[..full.len().min(5)];
                assert_eq!(
                    limited.len(),
                    expected.len(),
                    "len mismatch mode={} term={term} facet={with_facet}",
                    mode == Mode::Terms
                );
                for (actual, exp) in limited.iter().zip(expected) {
                    assert_eq!(actual.provider, exp.provider);
                    assert_eq!(actual.id, exp.id);
                    assert_eq!(actual.rank.to_bits(), exp.rank.to_bits());
                    assert_eq!(actual.snippet, exp.snippet);
                }
            }
        }
    }
}

#[test]
fn should_bulk_rebuild_avoids_128_cliff_and_incremental_updates_use_monotonic_rowids()
 {
    assert!(!should_bulk_rebuild(128, 1_872));
    assert!(!should_bulk_rebuild(200, 10_000));
    assert!(should_bulk_rebuild(800, 1_200));
    assert!(should_bulk_rebuild(40, 20));
    assert!(should_bulk_rebuild(1, 0));

    let directory = tempfile::tempdir().unwrap();
    let mut index =
        SearchIndex::at(&directory.path().join("index.db")).unwrap();

    let sessions: Vec<_> = (0..200)
        .map(|i| session(directory.path(), &format!("s-{i:03}"), 1))
        .collect();
    let reader = Reader(|s: &Session| Ok(format!("initial payload {}", s.id)));
    update(&mut index, &reader, &sessions);

    let max_before: i64 = index
        .connection
        .query_row("SELECT MAX(fts_rowid) FROM index_state", [], |r| r.get(0))
        .unwrap();

    // Expire 40 out of 200 (20% < 40%): takes incremental delete_batch path.
    let current = now();
    let old_ts = 35.0f64.mul_add(-DAY_SECONDS, current);
    index
        .connection
        .execute(
            "UPDATE index_state SET last_seen_at = ? WHERE session_id < 's-040'",
            [old_ts],
        )
        .unwrap();
    run_expiry_cleanup(&index.connection, current).unwrap();
    let remaining: i64 = index
        .connection
        .query_row("SELECT COUNT(*) FROM index_state", [], |r| r.get(0))
        .unwrap();
    assert_eq!(remaining, 160);
    let scope: HashSet<(String, String)> = sessions
        .iter()
        .map(|s| ("codex".into(), s.id.clone()))
        .collect();
    assert_eq!(
        index
            .search(&TextQuery::new("payload", Mode::Terms), &scope)
            .unwrap()
            .len(),
        160
    );

    // Incrementally update 20 surviving sessions; new rowids must be strictly > max_before.
    let updated_sessions: Vec<_> = (50..70)
        .map(|i| session(directory.path(), &format!("s-{i:03}"), 2))
        .collect();
    let reader2 = Reader(|s: &Session| Ok(format!("refreshed token {}", s.id)));
    update(&mut index, &reader2, &updated_sessions);

    let updated_rowids: Vec<i64> = index
        .connection
        .prepare(
            "SELECT fts_rowid FROM index_state              WHERE session_id >= 's-050' AND session_id < 's-070'",
        )
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(updated_rowids.len(), 20);
    assert!(updated_rowids.iter().all(|&rid| rid > max_before));
    assert_eq!(
        index
            .search(&TextQuery::new("refreshed", Mode::Terms), &scope)
            .unwrap()
            .len(),
        20
    );
    assert_eq!(
        index
            .search(&TextQuery::new("payload", Mode::Terms), &scope)
            .unwrap()
            .len(),
        140
    );
}
