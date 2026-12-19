use crate::providers::contract::{DiagnosticSink, RecoverableDiagnostic};
use crate::providers::jsonl;
use serde_json::Value;
use std::collections::HashSet;
use std::io::{self, BufRead, BufReader, Read};
use std::path::{Path, PathBuf};

pub const MAX_LINE_BYTES: usize = 16 * 1024 * 1024;

#[allow(
    clippy::case_sensitive_file_extension_comparisons,
    reason = "Codex writes lowercase rollout names"
)]
pub fn is_rollout(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| {
            name.starts_with("rollout-")
                && (name.ends_with(".jsonl") || name.ends_with(".jsonl.zst"))
        })
}

pub fn compressed(path: &Path) -> bool {
    path.extension().is_some_and(|extension| extension == "zst")
}

pub fn stem(path: &Path) -> String {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let name = name.strip_suffix(".zst").unwrap_or(&name);
    name.strip_suffix(".jsonl").unwrap_or(name).to_owned()
}

pub fn id(path: &Path) -> String {
    let stem = stem(path);
    let parts: Vec<_> = stem.split('-').collect();
    parts[parts.len().saturating_sub(5)..].join("-")
}

/// Codex keeps the plain rollout while it may still append to it.
pub fn prefer_plain(paths: &mut Vec<PathBuf>) {
    if !paths.iter().any(|path| compressed(path)) {
        return;
    }
    let plain: HashSet<_> = paths
        .iter()
        .filter(|path| !compressed(path))
        .cloned()
        .collect();
    paths.retain(|path| {
        !compressed(path) || !plain.contains(&path.with_extension(""))
    });
}

pub fn open(path: &Path) -> crate::Result<Box<dyn Read>> {
    let file = crate::storage::source_io::open(path)?;
    if !compressed(path) {
        return Ok(Box::new(file));
    }
    let decoder = ruzstd::decoding::StreamingDecoder::new(
        BufReader::with_capacity(64 * 1024, file),
    )
    .map_err(|error| format!("{}: {error}", path.display()))?;
    Ok(Box::new(crate::storage::zstd::BoundedReader::new(
        decoder,
        crate::storage::zstd::MAX_DECOMPRESSED_BYTES,
    )))
}

pub fn scan(
    path: &Path,
    diagnostics: &mut DiagnosticSink<'_>,
    mut append: impl FnMut(Value, &mut DiagnosticSink<'_>) -> crate::Result<()>,
) -> crate::Result<()> {
    if !compressed(path) {
        return jsonl::scan(path, diagnostics, append);
    }
    scan_lines(path, diagnostics, |line, diagnostics| {
        if let Some(value) = object(line) {
            append(value, diagnostics)?;
            Ok(true)
        } else {
            Ok(false)
        }
    })
}

/// Scans non-blank lines with skipped-record diagnostics. Returning Ok(false)
/// records a terminated line as skipped.
pub fn scan_lines(
    path: &Path,
    diagnostics: &mut DiagnosticSink<'_>,
    mut visit: impl FnMut(&[u8], &mut DiagnosticSink<'_>) -> crate::Result<bool>,
) -> crate::Result<()> {
    let mut skipped = Vec::new();
    let mut count = 0;
    lines(path, |number, line, terminated| {
        if !visit(line, diagnostics)? && terminated {
            count += 1;
            if skipped.len() < 5 {
                skipped.push(number);
            }
        }
        Ok(true)
    })?;
    if count > 0 {
        diagnostics(RecoverableDiagnostic::JsonlRecordsSkipped {
            path: path.to_owned(),
            count,
            lines: skipped,
        })?;
    }
    Ok(())
}

/// Visits non-blank lines with their 1-based numbers until `visit` stops.
pub fn lines(
    path: &Path,
    mut visit: impl FnMut(usize, &[u8], bool) -> crate::Result<bool>,
) -> crate::Result<()> {
    let mut reader = BufReader::with_capacity(64 * 1024, open(path)?);
    let mut line = Vec::new();
    let mut number = 0;
    let line_limit = u64::try_from(MAX_LINE_BYTES).unwrap_or(u64::MAX);
    loop {
        line.clear();
        let read = crate::storage::source_io::at(
            path,
            reader
                .by_ref()
                .take(line_limit.saturating_add(1))
                .read_until(b'\n', &mut line),
        )?;
        if read == 0 {
            return Ok(());
        }
        if line.len() > MAX_LINE_BYTES {
            return Err(crate::storage::source_io::Error::new(
                path,
                &io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "rollout line exceeded maximum length of \
                         {MAX_LINE_BYTES} bytes"
                    ),
                ),
            )
            .into());
        }
        number += 1;
        let terminated = matches!(line.last(), Some(b'\n' | b'\r'));
        if !line.iter().all(u8::is_ascii_whitespace)
            && !visit(number, &line, terminated)?
        {
            return Ok(());
        }
    }
}

pub fn object(line: &[u8]) -> Option<Value> {
    crate::compat::json::from_slice(line)
        .ok()
        .filter(Value::is_object)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::zstd::test_helpers::{raw_frame, rle_bomb};

    #[test]
    fn lines_reads_valid_zst_rollout() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rollout-2026-01-01-test.jsonl.zst");
        std::fs::write(&path, raw_frame(b"{\"a\":1}\n{\"b\":2}\n")).unwrap();

        let mut seen = Vec::new();
        lines(&path, |number, line, terminated| {
            seen.push((number, line.to_vec(), terminated));
            Ok(true)
        })
        .unwrap();

        assert_eq!(
            seen,
            vec![
                (1, b"{\"a\":1}\n".to_vec(), true),
                (2, b"{\"b\":2}\n".to_vec(), true),
            ]
        );
    }

    #[test]
    fn lines_rejects_unbounded_single_line_zst_bomb() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rollout-bomb-line.jsonl.zst");
        std::fs::write(&path, rle_bomb(3072, b' ')).unwrap();

        let err = lines(&path, |_, _, _| Ok(true)).unwrap_err();
        assert!(
            err.to_string().contains("maximum length"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn lines_rejects_multiline_zst_bomb_at_total_byte_cap() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rollout-bomb-total.jsonl.zst");
        // RLE of '\n' produces 384 MiB of 1-byte lines, bypassing the per-line
        // cap and exercising the BoundedReader total decompressed byte cap.
        std::fs::write(&path, rle_bomb(3072, b'\n')).unwrap();

        let err = lines(&path, |_, _, _| Ok(true)).unwrap_err();
        assert!(
            err.to_string().contains("maximum decompressed size"),
            "unexpected error: {err}"
        );
    }
}
