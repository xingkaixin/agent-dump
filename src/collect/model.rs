use agent_dump_core::providers::contract::ProviderInfo;
use agent_dump_core::query::Query;
use agent_dump_core::session::Session;
use jiff::civil::Date;
use serde::Serialize;
use std::path::PathBuf;

#[derive(Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Mode {
    Pm,
    Insight,
}
impl Mode {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Pm => "pm",
            Self::Insight => "insight",
        }
    }
    pub const fn fields(self) -> [&'static str; 3] {
        match self {
            Self::Pm => ["requests", "decisions", "outcomes"],
            Self::Insight => ["scene", "stuck", "turning"],
        }
    }
}

pub enum Action {
    Execute,
    DryRun,
    EmitPrompt,
    EmitBundle,
}

pub struct Operation {
    pub days: Option<i64>,
    pub since: Option<String>,
    pub until: Option<String>,
    pub save: Option<String>,
    pub output: Option<PathBuf>,
    pub mode: Mode,
    pub action: Action,
    pub json: bool,
    pub query: Option<Query>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BundleMessage {
    pub position: usize,
    pub role: String,
    pub text: String,
}

#[derive(Clone)]
pub struct Event {
    pub role: String,
    pub text: String,
}
impl Event {
    pub fn render(&self) -> String {
        format!(
            "[{}] role={} text={}",
            if self.role == "user" {
                "user_message"
            } else {
                "agent_message"
            },
            self.role,
            self.text
        )
    }
}

pub struct Entry {
    pub date: Date,
    pub session: Session,
    pub provider: &'static ProviderInfo,
    pub chunks: Vec<Vec<Event>>,
    pub messages: Vec<BundleMessage>,
}
impl Entry {
    pub fn uri(&self) -> String {
        format!("{}://{}", self.provider.scheme, self.session.id)
    }
}

pub type Summary = serde_json::Map<String, serde_json::Value>;

#[derive(Clone, Serialize)]
pub struct Group {
    pub date: String,
    pub project_directory: String,
    pub session_uris: Vec<String>,
    pub summary: Summary,
}
