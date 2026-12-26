mod agent_session;
mod dependencies;
pub mod gh;
pub mod git;
mod monitor;
pub mod tmux;

use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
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
    /// 最後に読み込んだ／保存した時点の各セッション（id -> JSON）。
    /// 保存時にディスクの現状と id 単位でマージし、GUI 版など
    /// 別プロセスが同時起動していても相手の変更を消さないための
    /// ベースライン。永続化はしない。
    baseline: HashMap<String, String>,
}

/// 永続化される形でのスナップショット。log など `#[serde(skip)]`
/// の項目は含まれないので、メモリ上だけの変化は「変更」と数えない。
fn snapshot(sessions: &[Session]) -> HashMap<String, String> {
    sessions
        .iter()
        .map(|s| (s.id.clone(), serde_json::to_string(s).unwrap_or_default()))
        .collect()
}

impl Store {
    /// ディスクとは未同期の Store。ベースラインは空なので、手元の
    /// セッションはすべて新規として保存時にマージされる。
    pub fn new(path: PathBuf, sessions: Vec<Session>) -> Self {
        Self {
            path,
            sessions,
            baseline: HashMap::new(),
        }
    }

    fn read_disk(path: &PathBuf) -> Result<Vec<Session>> {
        let sessions: Vec<Session> = match fs::read(path) {
            Ok(data) => serde_json::from_slice(&data).map_err(|e| e.to_string())?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e.to_string()),
        };
        // id は tmux セッション名そのもの。重複すると保存マージで
        // 片方が無言で消え、空や `:` 入りは別セッションを掴み得る。
        // 壊れたファイルとして開かず、上書きもしない。
        let mut seen = std::collections::HashSet::new();
        for s in &sessions {
            if s.id.is_empty()
                || s.id
                    .chars()
                    .any(|c| c.is_whitespace() || c.is_control() || matches!(c, ':' | '.'))
            {
                return Err(format!("sessions.json の id が不正です: {:?}", s.id));
            }
            if !seen.insert(&s.id) {
                return Err(format!("sessions.json に重複した id があります: {}", s.id));
            }
        }
        Ok(sessions)
    }

    pub fn load(path: PathBuf) -> Result<Self> {
        let sessions = Self::read_disk(&path)?;
        let baseline = snapshot(&sessions);
        Ok(Self {
            path,
            sessions,
            baseline,
        })
    }

    /// ディスク版を採用しつつ、永続化されない項目（log・監視状態・
    /// Codex のベースライン）は手元のものを引き継ぐ。
    fn adopt(disk: Session, local: Session) -> Session {
        let mut disk = disk;
        disk.log = local.log;
        disk.codex_baseline = local.codex_baseline;
        if disk.status == local.status {
            disk.monitor = local.monitor;
        }
        disk
    }

    /// 保存前にディスクの現状を読み直し、ベースラインと比べて
    /// id 単位でマージしてから書く。同時起動した別プロセスの
    /// 追加・変更・削除を無言で上書きしないため。
    /// - 片方だけ変更: 変更した側を採用
    /// - 両方変更: updated_at が新しい方（同値なら手元優先）
    /// - 片方で削除・もう片方未変更: 削除を反映
    /// - 片方で削除・もう片方変更: 変更した側を残す
    ///
    /// ディスクが読めない／壊れている場合は上書きせずエラーにする。
    pub fn save(&mut self) -> Result<()> {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let disk = Self::read_disk(&self.path)?;
        let disk_snapshot = snapshot(&disk);
        let disk_order: Vec<String> = disk.iter().map(|s| s.id.clone()).collect();
        let mut disk_by_id: HashMap<String, Session> =
            disk.into_iter().map(|s| (s.id.clone(), s)).collect();
        let mut merged = Vec::with_capacity(self.sessions.len());
        for local in std::mem::take(&mut self.sessions) {
            let base = self.baseline.get(&local.id);
            let local_json = serde_json::to_string(&local).unwrap_or_default();
            match disk_by_id.remove(&local.id) {
                Some(disk_session) => {
                    let disk_json = &disk_snapshot[&local.id];
                    let local_changed = base != Some(&local_json);
                    let disk_changed = base != Some(disk_json);
                    // 起動記録は単調: 一度起動したら未起動には戻ら
                    // ない。古い手元を持つ側が後から保存しても、
                    // 相手の（自動）起動を消さないための控え。
                    let launched = local.started || disk_session.started;
                    let conversations = [
                        (
                            local.agent_session_id.clone(),
                            local.agent,
                            local.project_path.clone(),
                        ),
                        (
                            disk_session.agent_session_id.clone(),
                            disk_session.agent,
                            disk_session.project_path.clone(),
                        ),
                    ];
                    let mut chosen = if local_json == *disk_json || (local_changed && !disk_changed)
                    {
                        local
                    } else if !local_changed && disk_changed {
                        Self::adopt(disk_session, local)
                    } else if disk_session.updated_at > local.updated_at {
                        // 両方変更。updated_at 同値なら手元を優先する。
                        Self::adopt(disk_session, local)
                    } else {
                        local
                    };
                    chosen.started |= launched;
                    // 会話 ID も起動側のものを失わない。ただし
                    // エージェント／作業先が変わる編集で意図的に
                    // リセットされた ID は復活させない。
                    if chosen.started && chosen.agent_session_id.is_none() {
                        for (conversation, agent, path) in conversations {
                            if conversation.is_some()
                                && agent == chosen.agent
                                && path == chosen.project_path
                            {
                                chosen.agent_session_id = conversation;
                                break;
                            }
                        }
                    }
                    merged.push(chosen);
                }
                // ディスクに無い: 手元で新規追加したものか、相手が
                // 削除したもの。未変更なら削除に従い、変更済みなら残す。
                None if base.is_some() && base == Some(&local_json) => {}
                None => merged.push(local),
            }
        }
        // 手元に無いディスク側: 相手の新規追加は末尾に取り込む。
        // 手元で削除したものは、相手が変更していなければ削除を反映し、
        // 変更していれば残す。
        for id in disk_order {
            let Some(disk_session) = disk_by_id.remove(&id) else {
                continue;
            };
            match self.baseline.get(&id) {
                Some(base) if *base == disk_snapshot[&id] => {}
                _ => merged.push(disk_session),
            }
        }
        self.sessions = merged;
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
            .map_err(|e| e.to_string())?;
        // 書き込みに成功してからベースラインを進める。失敗時に
        // 進めると、再試行で手元の変更が相手の旧版に負けてしまう。
        self.baseline = snapshot(&self.sessions);
        Ok(())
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
    fn card(id: &str, title: &str, updated_at: u64) -> Session {
        let mut s = Session::new(title.into(), "/p".into(), "t".into(), Agent::Codex);
        s.id = id.into();
        s.created_at = 1;
        s.updated_at = updated_at;
        s.last_activity_at = updated_at;
        s
    }

    fn temp_path() -> PathBuf {
        std::env::temp_dir().join(format!("kanban-merge-{}", uuid::Uuid::new_v4()))
    }

    fn titles(store: &Store) -> Vec<(&str, &str)> {
        store
            .sessions
            .iter()
            .map(|s| (s.id.as_str(), s.title.as_str()))
            .collect()
    }

    #[test]
    fn concurrent_add_and_edit_both_survive() {
        let path = temp_path();
        let mut seed = Store::new(path.clone(), vec![card("a", "A", 10), card("b", "B", 10)]);
        seed.save().unwrap();
        // GUI と TUI が同じファイルを読んだ状態。
        let mut one = Store::load(path.clone()).unwrap();
        let mut two = Store::load(path.clone()).unwrap();
        one.sessions.push(card("c", "C", 20));
        one.save().unwrap();
        two.sessions[1].title = "B2".into();
        two.sessions[1].updated_at = 30;
        two.save().unwrap();
        // 相手の追加は保存時に手元へも取り込まれる。
        assert_eq!(titles(&two), [("a", "A"), ("b", "B2"), ("c", "C")]);
        let loaded = Store::load(path.clone()).unwrap();
        assert_eq!(titles(&loaded), [("a", "A"), ("b", "B2"), ("c", "C")]);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn both_changed_newer_updated_at_wins() {
        let path = temp_path();
        let mut seed = Store::new(path.clone(), vec![card("a", "A", 10), card("b", "B", 10)]);
        seed.save().unwrap();
        let mut one = Store::load(path.clone()).unwrap();
        let mut two = Store::load(path.clone()).unwrap();
        one.sessions[0].title = "newer".into();
        one.sessions[0].updated_at = 200;
        one.sessions[1].title = "disk".into();
        one.sessions[1].updated_at = 100;
        one.save().unwrap();
        two.sessions[0].title = "older".into();
        two.sessions[0].updated_at = 100;
        // updated_at 同値なら保存する側（手元）を優先する。
        two.sessions[1].title = "local".into();
        two.sessions[1].updated_at = 100;
        two.save().unwrap();
        assert_eq!(titles(&two), [("a", "newer"), ("b", "local")]);
        let loaded = Store::load(path.clone()).unwrap();
        assert_eq!(titles(&loaded), [("a", "newer"), ("b", "local")]);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn local_deletion_reflected_unless_disk_changed() {
        let path = temp_path();
        let mut sample = card("s", "sample", 10);
        sample.sample = true;
        let mut seed = Store::new(path.clone(), vec![card("a", "A", 10), sample]);
        seed.save().unwrap();
        // seed の sample 除去相当: ディスク未変更なら削除が反映される。
        let mut one = Store::load(path.clone()).unwrap();
        one.sessions.retain(|s| !s.sample);
        one.save().unwrap();
        assert_eq!(titles(&Store::load(path.clone()).unwrap()), [("a", "A")]);
        // 相手が変更済みのカードは、こちらで消しても残る。
        let mut seed = Store::new(path.clone(), vec![card("a", "A", 10), card("b", "B", 10)]);
        seed.save().unwrap();
        let mut one = Store::load(path.clone()).unwrap();
        let mut two = Store::load(path.clone()).unwrap();
        two.sessions[1].title = "B2".into();
        two.sessions[1].updated_at = 20;
        two.save().unwrap();
        one.sessions.retain(|s| s.id != "b");
        one.save().unwrap();
        assert_eq!(titles(&one), [("a", "A"), ("b", "B2")]);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn disk_deletion_drops_unchanged_but_keeps_changed() {
        let path = temp_path();
        let mut seed = Store::new(path.clone(), vec![card("a", "A", 10), card("b", "B", 10)]);
        seed.save().unwrap();
        let mut one = Store::load(path.clone()).unwrap();
        let mut two = Store::load(path.clone()).unwrap();
        two.sessions.retain(|s| s.id != "a");
        two.save().unwrap();
        // 未変更のまま保存しても、相手の削除を復活させない。
        one.save().unwrap();
        assert_eq!(titles(&one), [("b", "B")]);
        // 手元で変更済みなら削除されずに残る。
        let mut seed = Store::new(path.clone(), vec![card("a", "A", 10), card("b", "B", 10)]);
        seed.save().unwrap();
        let mut one = Store::load(path.clone()).unwrap();
        let mut two = Store::load(path.clone()).unwrap();
        two.sessions.retain(|s| s.id != "a");
        two.save().unwrap();
        one.sessions[0].title = "A2".into();
        one.sessions[0].updated_at = 20;
        one.save().unwrap();
        assert_eq!(titles(&one), [("a", "A2"), ("b", "B")]);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn merge_never_loses_launch_record() {
        // 片方が自動起動して保存した後、古い手元を持つもう片方が
        // 衝突エラー等で未起動のまま保存しても、起動記録と会話 ID
        // は消えない（started は一度 true になれば戻らない）。
        let path = temp_path();
        let mut seed = Store::new(path.clone(), vec![card("a", "A", 10)]);
        seed.save().unwrap();
        let mut one = Store::load(path.clone()).unwrap();
        let mut two = Store::load(path.clone()).unwrap();
        one.sessions[0].status = Status::Running;
        one.sessions[0].started = true;
        one.sessions[0].agent_session_id = Some("conv".into());
        one.sessions[0].updated_at = 100;
        one.save().unwrap();
        two.sessions[0].status = Status::Attention;
        two.sessions[0].attention_reason = Some(Reason::Error);
        two.sessions[0].updated_at = 200;
        two.save().unwrap();
        assert!(two.sessions[0].started);
        assert_eq!(two.sessions[0].agent_session_id.as_deref(), Some("conv"));
        let loaded = Store::load(path.clone()).unwrap();
        assert!(loaded.sessions[0].started);
        assert_eq!(loaded.sessions[0].agent_session_id.as_deref(), Some("conv"));
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn broken_disk_file_is_not_clobbered() {
        let path = temp_path();
        let mut seed = Store::new(path.clone(), vec![card("a", "A", 10)]);
        seed.save().unwrap();
        let mut one = Store::load(path.clone()).unwrap();
        fs::write(&path, "broken").unwrap();
        one.sessions[0].title = "A2".into();
        assert!(one.save().is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "broken");
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn duplicate_or_broken_ids_are_not_silently_dropped() {
        let path = temp_path();
        // 重複 id は保存マージで片方が無言で消えるため、開かずに
        // エラーにする（ファイルは上書きしない）。
        let mut seed = Store::new(path.clone(), vec![card("a", "A", 10), card("a", "A2", 10)]);
        seed.save().unwrap();
        let before = fs::read_to_string(&path).unwrap();
        assert!(Store::load(path.clone()).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), before);
        // 空 id は capture が別セッションを掴み得るので同様に弾く。
        fs::remove_file(&path).unwrap();
        let mut seed = Store::new(path.clone(), vec![card("", "A", 10)]);
        seed.save().unwrap();
        assert!(Store::load(path.clone()).is_err());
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
        self.transition_with(status, tmux::signal, tmux::capture, tmux::start)
    }

    fn transition_with(
        &mut self,
        status: Status,
        signal: impl Fn(&str, bool) -> Result<()>,
        capture: impl Fn(&str) -> Result<String>,
        start: impl Fn(&Session, &[String]) -> Result<()>,
    ) -> Result<()> {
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
                signal(&self.id, true)?;
            } else if self.status == Status::Paused {
                // 再起動で tmux が消えた一時停止カードには CONT の
                // 送り先がない。capture も失敗するなら消えたものとして
                // 進め、実行中への移動では下の resume 起動に回す。
                // セッションが生きているのに signal だけ失敗した
                // 場合は、止まったまま進めないようエラーにする。
                if let Err(e) = signal(&self.id, false)
                    && capture(&self.id).is_ok()
                {
                    return Err(e);
                }
            }
            if status == Status::Running {
                // 手元が未起動でも tmux セッションが生きていれば、
                // 同時起動した相手が先に（自動）起動したか、起動直後
                // 保存前に落ちたもの。再 launch すると同名衝突で
                // エラーになり、動いているエージェントが未起動の
                // エラー停止に化けるので、既存セッションを引き継ぐ。
                // 両者がほぼ同時に launch して衝突した場合も同じ。
                if capture(&self.id).is_err() {
                    match self.launch(|s, args| start(s, args)) {
                        Ok(()) => {}
                        Err(_) if capture(&self.id).is_ok() => {}
                        Err(e) => return Err(e),
                    }
                }
                if !self.started {
                    self.log.clear();
                }
                self.started = true;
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

    #[test]
    fn paused_card_restores_after_tmux_gone() {
        use std::cell::RefCell;
        let mut s = Session::new("x".into(), ".".into(), "task".into(), Agent::Claude);
        s.started = true;
        s.agent_session_id = Some("saved".into());
        s.status = Status::Paused;
        // 再起動後: CONT の送り先も capture 先も無い。詰まらずに
        // 会話 ID で resume 起動する。
        let launched = RefCell::new(Vec::new());
        s.transition_with(
            Status::Running,
            |_, _| Err("no session".into()),
            |_| Err("no session".into()),
            |_, args| {
                *launched.borrow_mut() = args.to_vec();
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(launched.into_inner(), ["claude", "--resume", "saved"]);
        assert_eq!(s.status, Status::Running);
        // 実行中以外へも移せる（完了・アーカイブで片付けられる）。
        s.status = Status::Paused;
        s.transition_with(
            Status::Done,
            |_, _| Err("no session".into()),
            |_| Err("no session".into()),
            |_, _| panic!("must not launch"),
        )
        .unwrap();
        assert_eq!(s.status, Status::Done);
        // セッションが生きているのに CONT だけ失敗したら止める。
        s.status = Status::Paused;
        assert!(
            s.transition_with(
                Status::Running,
                |_, _| Err("kill failed".into()),
                |_| Ok("log".into()),
                |_, _| panic!("must not launch"),
            )
            .is_err()
        );
        assert_eq!(s.status, Status::Paused);
    }

    #[test]
    fn unstarted_card_adopts_existing_tmux_session() {
        // GUI/TUI 同時起動で相手が先に自動起動した場合や、起動直後
        // 保存前に落ちた場合、手元は未起動でも tmux セッションは
        // 生きている。再度 launch すると同名衝突でエラーになり、
        // 動いているエージェントが「エラー停止・未起動」に化ける。
        // 既存セッションを引き継いで起動済みにする。
        let mut s = Session::new("x".into(), ".".into(), "task".into(), Agent::Claude);
        s.transition_with(
            Status::Running,
            |_, _| panic!("must not signal"),
            |_| Ok("log".into()),
            |_, _| panic!("must not launch"),
        )
        .unwrap();
        assert_eq!(s.status, Status::Running);
        assert!(s.started);
    }

    #[test]
    fn launch_collision_with_concurrent_start_adopts_session() {
        // 両プロセスがほぼ同時に launch した場合、負けた側は
        // 同名セッション衝突で失敗するが、その時点で勝者の
        // セッションは存在するので引き継ぐ。
        use std::cell::Cell;
        let captures = Cell::new(0);
        let mut s = Session::new("x".into(), ".".into(), "task".into(), Agent::Claude);
        s.transition_with(
            Status::Running,
            |_, _| panic!("must not signal"),
            |_| {
                captures.set(captures.get() + 1);
                if captures.get() == 1 {
                    Err("no session".into())
                } else {
                    Ok("log".into())
                }
            },
            |_, _| Err("duplicate session".into()),
        )
        .unwrap();
        assert_eq!(s.status, Status::Running);
        assert!(s.started);
    }

    #[test]
    fn alive_session_is_not_relaunched() {
        // 二重の再開操作でも、生きているセッションは起動し直さない。
        let mut s = Session::new("x".into(), ".".into(), "task".into(), Agent::Claude);
        s.started = true;
        s.status = Status::Attention;
        s.transition_with(
            Status::Running,
            |_, _| panic!("must not signal"),
            |_| Ok("log".into()),
            |_, _| panic!("must not launch"),
        )
        .unwrap();
        assert_eq!(s.status, Status::Running);
    }
}
