mod agent_session;
mod dependencies;
pub mod gh;
pub mod git;
mod monitor;
pub mod tmux;

use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::PathBuf,
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};

pub type Result<T> = std::result::Result<T, String>;

pub fn run(cmd: &mut Command) -> Result<String> {
    let out = cmd
        .output()
        .map_err(|e| format!("{:?}: {e}", cmd.get_program()))?;
    if !out.status.success() {
        return Err(format!(
            "{:?}: {} {}",
            cmd.get_program(),
            out.status,
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_owned())
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Todo,
    Running,
    Attention,
    Review,
    Done,
    Paused,
    Archived,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    Waiting,
    Error,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq)]
pub enum Agent {
    Claude,
    Muse,
    Codex,
}

impl Agent {
    pub fn executable(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Muse => "muse",
            Self::Codex => "codex",
        }
    }

    /// Environment variable that overrides the launch command for this
    /// agent (path plus optional fixed arguments). Unset or blank means
    /// the bare `executable()` name, resolved through PATH.
    pub fn command_env(self) -> &'static str {
        match self {
            Self::Claude => "AGENT_KANBAN_CLAUDE_CMD",
            Self::Muse => "AGENT_KANBAN_MUSE_CMD",
            Self::Codex => "AGENT_KANBAN_CODEX_CMD",
        }
    }
}

#[derive(Serialize, Deserialize, Clone)]
pub struct Session {
    pub id: String,
    pub title: String,
    pub instruction: String,
    pub project_path: String,
    pub branch: String,
    pub worktree_path: Option<String>,
    pub agent: Agent,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub depends_on: Vec<String>,
    #[serde(skip)]
    codex_baseline: Option<agent_session::Baseline>,
    pub status: Status,
    pub attention_reason: Option<Reason>,
    pub issue_number: Option<u32>,
    pub pr_number: Option<u32>,
    pub created_at: u64,
    pub updated_at: u64,
    pub last_activity_at: u64,
    pub sample: bool,
    pub started: bool,
    #[serde(skip)]
    pub log: String,
    #[serde(skip)]
    monitor: monitor::Monitor,
}

impl Session {
    pub fn new(title: String, project_path: String, instruction: String, agent: Agent) -> Self {
        let time = now();
        Self {
            id: uuid::Uuid::new_v4().simple().to_string(),
            title,
            project_path,
            instruction,
            agent,
            agent_session_id: None,
            depends_on: Vec::new(),
            codex_baseline: None,
            branch: String::new(),
            worktree_path: None,
            status: Status::Todo,
            attention_reason: None,
            issue_number: None,
            pr_number: None,
            created_at: time,
            updated_at: time,
            last_activity_at: time,
            sample: false,
            started: false,
            log: String::new(),
            monitor: Default::default(),
        }
    }

    pub fn validated(title: &str, path: &str, instruction: &str, agent: Agent) -> Result<Self> {
        let dir = fs::canonicalize(path).map_err(|e| e.to_string())?;
        if !dir.is_dir()
            || title.trim().is_empty()
            || instruction.trim().is_empty()
            || instruction.trim_start().starts_with('-')
        {
            return Err(
                "ディレクトリ・タイトル・指示文を確認してください（先頭の - は不可）".into(),
            );
        }
        let mut s = Self::new(
            title.into(),
            dir.to_string_lossy().into_owned(),
            instruction.into(),
            agent,
        );
        s.branch = git::branch(&s.project_path).unwrap_or_default();
        Ok(s)
    }

    pub fn edit(&mut self, title: &str, path: &str, instruction: &str, agent: Agent) -> Result<()> {
        if self.started && !self.sample {
            return Err(
                "起動済みのため編集できません。指示の変更は追加指示で送ってください".into(),
            );
        }
        if self.status != Status::Todo {
            return Err("未着手のみ編集できます".into());
        }
        let draft = Self::validated(title, path, instruction, agent)?;
        if self.agent != draft.agent || self.project_path != draft.project_path {
            self.agent_session_id = None;
            self.codex_baseline = None;
        }
        if self.project_path != draft.project_path {
            self.worktree_path = None;
        }
        self.title = draft.title;
        self.project_path = draft.project_path;
        self.instruction = draft.instruction;
        self.agent = draft.agent;
        self.branch = match &self.worktree_path {
            Some(dir) => git::branch(dir).unwrap_or_default(),
            None => draft.branch,
        };
        self.updated_at = now();
        Ok(())
    }

    pub fn send_instruction(&mut self, text: &str) -> Result<()> {
        self.send_with(text, tmux::send_instruction)
    }

    fn send_with(&mut self, text: &str, send: impl FnOnce(&str, &str) -> Result<()>) -> Result<()> {
        if !self.started || self.sample {
            return Err("未起動です".into());
        }
        if text.trim().is_empty() {
            return Err("追加指示を入力してください".into());
        }
        send(&self.id, text)?;
        self.monitor = Default::default();
        if matches!(self.status, Status::Attention | Status::Review) {
            self.change(Status::Running, None);
        }
        Ok(())
    }

    pub fn change(&mut self, status: Status, reason: Option<Reason>) {
        if !matches!(status, Status::Running | Status::Attention) {
            self.monitor = Default::default();
        }
        self.status = status;
        self.attention_reason = if status == Status::Attention {
            Some(reason.unwrap_or(Reason::Waiting))
        } else {
            None
        };
        self.updated_at = now();
    }
}

pub struct Store {
    pub path: PathBuf,
    pub sessions: Vec<Session>,
}

impl Store {
    pub fn load(path: PathBuf) -> Result<Self> {
        let sessions = match fs::read(&path) {
            Ok(data) => serde_json::from_slice(&data).map_err(|e| e.to_string())?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e.to_string()),
        };
        Ok(Self { path, sessions })
    }

    pub fn save(&self) -> Result<()> {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let tmp = self
            .path
            .with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
        let bytes = serde_json::to_vec_pretty(&self.sessions).map_err(|e| e.to_string())?;
        fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&tmp)
            .and_then(|mut f| f.write_all(&bytes))
            .and_then(|_| fs::rename(tmp, &self.path))
            .map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn transitions_and_storage() {
        let mut s = Session::new("test".into(), "/tmp".into(), "task".into(), Agent::Muse);
        s.change(Status::Running, None);
        s.observe("Continue? [y/n]".into());
        assert_eq!(s.attention_reason, Some(Reason::Waiting));
        s.observe("working".into());
        assert_eq!(s.status, Status::Running);
        assert_eq!(s.attention_reason, None);
        let path = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let mut store = Store::load(path.clone()).unwrap();
        store.sessions.push(s);
        store.save().unwrap();
        let loaded = Store::load(path.clone()).unwrap();
        assert_eq!(loaded.sessions[0].instruction, "task");
        assert!(loaded.sessions[0].log.is_empty());
        fs::remove_file(path).unwrap();
    }
}

impl Store {
    pub fn open(seed: bool) -> Result<Self> {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or("HOME 未設定")?;
        #[cfg(target_os = "macos")]
        let base = home.join("Library/Application Support");
        #[cfg(not(target_os = "macos"))]
        let base = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| home.join(".local/share"));
        let dir = base.join("dev.agent-kanban.desktop");
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let path = dir.join("sessions.json");
        let first = !path.try_exists().map_err(|e| e.to_string())?;
        let mut store = Self::load(path)?;
        if first || seed {
            store.seed();
            store.save()?;
        }
        Ok(store)
    }

    pub fn seed(&mut self) {
        use Status::*;
        self.sessions.retain(|s| !s.sample);

        for (i, (title, project, branch, state)) in [
            ("検索結果の並び順を調整", "atlas", "fix/search", Todo),
            ("設定画面の多言語対応", "orbit", "feat/i18n", Running),
            ("API の型定義を更新", "atlas", "feat/schema", Running),
            ("認証フローの統合テスト", "atlas", "test/auth", Attention),
            ("CI キャッシュの修正", "orbit", "fix/cache", Attention),
            ("通知センターの実装", "orbit", "feat/inbox", Review),
            ("依存パッケージの更新", "atlas", "chore/deps", Done),
        ]
        .into_iter()
        .enumerate()
        {
            let mut s = Session::new(
                title.into(),
                format!("/demo/{project}"),
                format!("{title}を行い、テスト結果を報告してください。"),
                if i % 2 == 0 {
                    Agent::Claude
                } else {
                    Agent::Muse
                },
            );
            s.sample = true;
            s.created_at -= (i as u64 + 1) * 425;
            s.branch = branch.into();
            s.issue_number = Some(124 + i as u32);
            if i >= 5 {
                s.pr_number = Some(180 + i as u32);
            }
            s.change(state, (i == 4).then_some(Reason::Error));
            self.sessions.push(s);
        }
    }

    pub fn poll(&mut self) -> bool {
        let mut dirty = agent_session::detect(&mut self.sessions);
        for s in &mut self.sessions {
            if s.sample || !s.started || !matches!(s.status, Status::Running | Status::Attention) {
                continue;
            }
            match tmux::capture(&s.id) {
                Ok(log) => dirty |= s.observe(log),
                Err(e) if s.log != e => {
                    s.log = e;
                    s.change(Status::Attention, Some(Reason::Error));
                    dirty = true;
                }
                _ => {}
            }
        }

        dirty | self.start_ready()
    }
}

pub const LANES: [Status; 5] = [
    Status::Todo,
    Status::Running,
    Status::Attention,
    Status::Review,
    Status::Done,
];

impl Status {
    pub fn label(self) -> &'static str {
        match self {
            Self::Todo => "未着手",
            Self::Running => "実行中",
            Self::Attention => "要対応",
            Self::Review => "レビュー可",
            Self::Done => "完了",
            Self::Paused => "一時停止",
            Self::Archived => "アーカイブ",
        }
    }
}

impl Session {
    pub fn lane(&self) -> Status {
        match self.status {
            Status::Paused => Status::Running,
            other => other,
        }
    }

    pub fn badge(&self) -> &'static str {
        match (self.status, self.attention_reason) {
            (Status::Attention, Some(Reason::Error)) => "エラー停止",
            (Status::Attention, _) => "返答待ち",
            _ => self.status.label(),
        }
    }

    pub fn transition(&mut self, status: Status) -> Result<()> {
        // 未着手＝未指示。起動済みを戻すと編集できてしまい、編集後の
        // 指示文が生きているセッションに渡らないまま消える。
        if status == Status::Todo && self.status != Status::Todo && self.started && !self.sample {
            return Err(
                "起動済みのため未着手には戻せません。指示の変更は追加指示で送ってください".into(),
            );
        }
        if self.status == status && status != Status::Running {
            return Ok(());
        }
        if !self.sample {
            if status == Status::Paused {
                if !self.started {
                    return Err("未起動です".into());
                }
                tmux::signal(&self.id, true)?;
            } else if self.status == Status::Paused {
                tmux::signal(&self.id, false)?;
            }
            if status == Status::Running && (!self.started || tmux::capture(&self.id).is_err()) {
                self.launch(tmux::start)?;
                self.started = true;
                self.log.clear();
            }
        }
        self.change(status, None);

        Ok(())
    }
}

mod board;
pub use board::{Board, links};

#[cfg(test)]
mod compatibility {
    use super::*;

    #[test]
    fn gui_json_round_trip() {
        let input = serde_json::json!([{
            "id": "1234567890abcdef1234567890abcdef",
            "title": "test", "instruction": "task", "project_path": "/tmp",
            "branch": "test", "worktree_path": "/tmp/tree", "agent": "Claude",
            "status": "attention", "attention_reason": "error",
            "issue_number": 22, "pr_number": null,
            "created_at": 1, "updated_at": 2, "last_activity_at": 3,
            "sample": false, "started": true
        }]);
        let mut items: Vec<Session> = serde_json::from_value(input.clone()).unwrap();
        items[0].log = "private".into();
        assert_eq!(serde_json::to_value(items).unwrap(), input);
    }
}

#[cfg(test)]
mod action_tests {
    use super::*;

    #[test]
    fn edit_only_todo() {
        let mut s = Session::new("old".into(), "/old".into(), "task".into(), Agent::Claude);
        let id = s.id.clone();
        s.created_at = 1;
        s.updated_at = 0;
        s.branch = "stale".into();
        for (title, path, task) in [
            (" ", ".", "ok"),
            ("x", "Cargo.toml", "ok"),
            ("x", ".", " "),
            ("x", ".", " -flag"),
        ] {
            assert!(s.edit(title, path, task, Agent::Muse).is_err());
        }
        assert_eq!(s.title, "old");
        s.edit("new", ".", "next", Agent::Codex).unwrap();
        assert_eq!(
            (s.id.as_str(), s.created_at, s.status),
            (id.as_str(), 1, Status::Todo)
        );
        assert!(s.updated_at > 0);
        assert_eq!(
            s.project_path,
            fs::canonicalize(".").unwrap().to_string_lossy()
        );
        assert_eq!(s.branch, git::branch(".").unwrap_or_default());
        assert_eq!(s.instruction, "next");
        assert_eq!(s.agent.executable(), "codex");
        s.status = Status::Running;
        assert!(s.edit("bad", ".", "task", Agent::Muse).is_err());
        assert_eq!(s.title, "new");
    }

    #[test]
    fn started_cannot_return_to_todo_or_edit() {
        let mut s = Session::new("x".into(), ".".into(), "task".into(), Agent::Claude);
        // 未起動なら未着手へ戻せる。
        s.status = Status::Review;
        s.transition(Status::Todo).unwrap();
        s.started = true;
        for status in [
            Status::Running,
            Status::Attention,
            Status::Review,
            Status::Done,
            Status::Paused,
            Status::Archived,
        ] {
            s.status = status;
            let err = s.transition(Status::Todo).unwrap_err();
            assert!(err.contains("未着手には戻せません"), "{err}");
            assert_eq!(s.status, status);
            let err = s.edit("y", ".", "next", Agent::Claude).unwrap_err();
            assert!(err.contains("起動済みのため編集できません"), "{err}");
            assert_eq!(s.title, "x");
        }
        // 旧データ等で既に未着手にいる起動済みも編集不可。
        // 未着手のままの遷移は無操作で通る（実行中への移動は再開扱い）。
        s.status = Status::Todo;
        s.transition(Status::Todo).unwrap();
        let err = s.edit("y", ".", "next", Agent::Claude).unwrap_err();
        assert!(err.contains("起動済みのため編集できません"), "{err}");
        assert_eq!(s.instruction, "task");
    }

    #[test]
    fn send_only_resumes_after_success() {
        let mut s = Session::new("x".into(), ".".into(), "task".into(), Agent::Claude);
        assert!(s.send_with("x", |_, _| panic!()).is_err());
        s.started = true;
        s.change(Status::Attention, None);
        assert!(s.send_with("  ", |_, _| panic!()).is_err());
        assert!(s.send_with("x", |_, _| Err("missing".into())).is_err());
        assert_eq!(s.status, Status::Attention);
        let id = s.id.clone();
        s.send_with("-x $(echo hi)", |target, text| {
            assert_eq!((target, text), (id.as_str(), "-x $(echo hi)"));
            Ok(())
        })
        .unwrap();
        assert_eq!(s.status, Status::Running);
        assert!(s.attention_reason.is_none());
    }
}
