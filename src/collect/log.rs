use agent_dump_core::config::LoggingConfig;
use agent_dump_core::output::i18n::terminal;
use agent_dump_core::query::transcript::search_value;
use agent_dump_core::session::timestamp::Timestamp;
use agent_dump_core::storage::source_io::path_text;
use agent_dump_core::storage::{private_files, source_io};
use serde_json::{Value, json};
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};

enum LogState {
    Unopened,
    Open(BufWriter<File>),
    Failed,
}

pub struct Logger {
    config: LoggingConfig,
    run_id: String,
    failed: AtomicBool,
    state: Mutex<LogState>,
    zh: bool,
}

fn open_log_file(path: &Path) -> crate::Result<BufWriter<File>> {
    if let Some(parent) = path.parent() {
        private_files::ensure_directory(parent)?;
    }
    let mut options = std::fs::OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options
        .open(path)
        .map_err(|e| source_io::Error::new(path, &e))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = file.set_permissions(std::fs::Permissions::from_mode(0o600));
    }
    Ok(BufWriter::with_capacity(16 * 1024, file))
}

impl Logger {
    pub fn new(config: LoggingConfig, zh: bool) -> Self {
        Self {
            config,
            run_id: uuid::Uuid::new_v4().to_string(),
            failed: AtomicBool::new(false),
            state: Mutex::new(LogState::Unopened),
            zh,
        }
    }

    fn report_failure(
        &self,
        state: &mut LogState,
        error: &dyn std::fmt::Display,
    ) {
        *state = LogState::Failed;
        self.failed.store(true, Ordering::Release);
        eprintln!(
            "{}",
            terminal(
                "COLLECT_LOG_WRITE_FAILED",
                self.zh,
                &[
                    ("path", path_text(&self.config.path)),
                    ("error", error.to_string()),
                ]
            )
        );
    }

    #[allow(
        clippy::significant_drop_tightening,
        reason = "Serialize writes and emit only one failure warning across concurrent workers"
    )]
    pub fn log(&self, event: &str, payload: Value) {
        if !self.config.enabled || self.failed.load(Ordering::Acquire) {
            return;
        }
        let mut record = json!({
            "timestamp": Timestamp::now().iso_local(),
            "event": event,
            "run_id": self.run_id
        });
        if let Value::Object(payload) = payload {
            record.as_object_mut().unwrap().extend(payload);
        }
        let mut line = search_value(&record);
        line.push('\n');

        let mut state =
            self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if matches!(*state, LogState::Failed) {
            return;
        }
        if matches!(*state, LogState::Unopened) {
            match open_log_file(&self.config.path) {
                Ok(writer) => *state = LogState::Open(writer),
                Err(error) => {
                    self.report_failure(&mut state, &error);
                    return;
                }
            }
        }
        if let LogState::Open(writer) = &mut *state {
            let flush = matches!(
                event,
                "collect_run_start" | "collect_run_finish" | "collect_run_fail"
            );
            let result = writer
                .write_all(line.as_bytes())
                .and_then(|()| if flush { writer.flush() } else { Ok(()) });
            if let Err(error) = result {
                self.report_failure(&mut state, &error);
            }
        }
    }

    #[allow(
        clippy::significant_drop_tightening,
        reason = "Keep failure reporting serialized with flush under the log mutex"
    )]
    pub fn flush(&self) {
        if !self.config.enabled || self.failed.load(Ordering::Acquire) {
            return;
        }
        let mut state =
            self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let result = if let LogState::Open(writer) = &mut *state {
            writer.flush()
        } else {
            return;
        };
        if let Err(error) = result {
            self.report_failure(&mut state, &error);
        }
    }
}

impl Drop for Logger {
    fn drop(&mut self) {
        self.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logger_keeps_single_handle_writes_concurrently_and_flushes_on_drop() {
        let base = std::env::temp_dir()
            .join(format!("agent-dump-log-test-{}", uuid::Uuid::new_v4()));
        let path = base.join("nested").join("collect.jsonl");
        let logger = Logger::new(
            LoggingConfig {
                enabled: true,
                path: path.clone(),
            },
            false,
        );

        std::thread::scope(|scope| {
            for worker in 0..8 {
                let logger = &logger;
                scope.spawn(move || {
                    for i in 0..25 {
                        logger.log(
                            "llm_request",
                            json!({"worker": worker, "seq": i}),
                        );
                    }
                });
            }
        });
        drop(logger);

        let raw = std::fs::read_to_string(&path).unwrap();
        let mut count = 0usize;
        for line in raw.lines() {
            let value: Value = serde_json::from_str(line).unwrap();
            assert_eq!(value["event"], "llm_request");
            count += 1;
        }
        assert_eq!(count, 200);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        let _ = std::fs::remove_dir_all(&base);
    }
}
