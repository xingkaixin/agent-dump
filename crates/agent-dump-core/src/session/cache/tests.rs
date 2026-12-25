use super::*;
use crate::providers::contract::{Discovery, Lookup, Window};
use crate::session::Stats;
use crate::session::timestamp::Timestamp;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};

struct Reader<F>(F);

impl<F: Fn(&Session) -> crate::Result<SessionData> + Send + Sync> Provider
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

fn session(root: &Path, id: &str) -> Session {
    Session::new(
        id.into(),
        id.into(),
        root.join(id),
        Timestamp::UNIX_EPOCH,
        Timestamp::UNIX_EPOCH,
    )
}

fn payload(session: &Session) -> SessionData {
    session.payload(Vec::new(), Stats::default())
}

#[test]
fn source_and_session_signals_invalidate_cached_payloads() {
    let root = tempfile::tempdir().unwrap();
    let reads = AtomicUsize::new(0);
    let provider = Reader(|session: &Session| {
        reads.fetch_add(1, Ordering::SeqCst);
        Ok(payload(session))
    });
    let cache = SessionDataCache::default();
    let mut session = session(root.path(), "source");
    for step in 0..6 {
        match step {
            1 => std::fs::write(&session.source_path, "first").unwrap(),
            2 => std::fs::write(&session.source_path, "longer replacement")
                .unwrap(),
            3 => std::fs::remove_file(&session.source_path).unwrap(),
            4 => session.title = "new title".into(),
            5 => session.updated_at = Timestamp::from_microsecond(1).unwrap(),
            _ => {}
        }
        let first = cache
            .get("test", &provider, &session, false, &mut |_| Ok(()))
            .unwrap();
        let second = cache
            .get("test", &provider, &session, false, &mut |_| Ok(()))
            .unwrap();
        assert!(Arc::ptr_eq(&first, &second));
    }
    assert_eq!(reads.load(Ordering::SeqCst), 6);
    cache
        .get("another provider", &provider, &session, false, &mut |_| {
            Ok(())
        })
        .unwrap();
    assert_eq!(reads.load(Ordering::SeqCst), 7);
}

struct FingerprintedProvider;

impl Provider for FingerprintedProvider {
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
        Ok(payload(session))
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
    fn session_fingerprint(&self, session: &Session) -> Option<String> {
        session
            .source_metadata
            .get("fingerprint")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
    }
}

#[test]
fn per_session_fingerprint_isolates_shared_database_writes() {
    let root = tempfile::tempdir().unwrap();
    let db = root.path().join("shared.sqlite");
    std::fs::write(&db, "v1").unwrap();

    let mut s1 = session(root.path(), "s1");
    s1.source_path.clone_from(&db);
    s1.source_metadata = serde_json::json!({"fingerprint": "fp-1"});

    let mut s2 = session(root.path(), "s2");
    s2.source_path.clone_from(&db);
    s2.source_metadata = serde_json::json!({"fingerprint": "fp-2"});

    let mut stat_cache = StatCache::new();
    let sig1_before = SessionSignal::new_with_cache(
        &FingerprintedProvider,
        &s1,
        &mut stat_cache,
    )
    .signature();
    let sig2_before = SessionSignal::new_with_cache(
        &FingerprintedProvider,
        &s2,
        &mut stat_cache,
    )
    .signature();
    assert!(stat_cache.contains_key(&db));

    // Mutate the shared DB file and only s1's per-session fingerprint.
    std::fs::write(&db, "v2-much-longer-shared-db").unwrap();
    s1.source_metadata = serde_json::json!({"fingerprint": "fp-1-edited"});

    let mut stat_cache_after = StatCache::new();
    let sig1_after = SessionSignal::new_with_cache(
        &FingerprintedProvider,
        &s1,
        &mut stat_cache_after,
    )
    .signature();
    let sig2_after = SessionSignal::new_with_cache(
        &FingerprintedProvider,
        &s2,
        &mut stat_cache_after,
    )
    .signature();

    assert_ne!(sig1_before, sig1_after);
    assert_eq!(sig2_before, sig2_after);
}

#[test]
fn estimated_serialized_len_tracks_transcript_growth() {
    let root = tempfile::tempdir().unwrap();
    let s = session(root.path(), "s");
    let small = payload(&s);
    let mut big_msg = crate::session::Message::new(
        "m1".into(),
        "assistant",
        1000,
        vec![crate::session::Part::text("x".repeat(64 * 1024), 1000)],
    );
    big_msg.model = Some(serde_json::json!("gpt-5"));
    let large = s.payload(vec![big_msg], Stats::default());

    let small_len = serialized_len(&small);
    let large_len = serialized_len(&large);
    assert!(small_len > 0 && small_len < 1024);
    assert!(large_len > 64 * 1024);
}
