use crate::{Agent, Result, Session};
use std::{
    collections::HashSet,
    fs,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

/// Split an override command into argv words, shell-style: whitespace
/// separates words, single quotes are literal, double quotes and backslash
/// escape the next character. Nothing is evaluated or expanded; the words
/// are handed to tmux as separate argv entries, so quoting here can never
/// turn into shell syntax. Returns None on an unterminated quote or a
/// trailing backslash.
fn split_command(value: &str) -> Option<Vec<String>> {
    let mut args = Vec::new();
    let mut word = String::new();
    let mut started = false;
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        match c {
            c if c.is_whitespace() => {
                if started {
                    args.push(std::mem::take(&mut word));
                    started = false;
                }
            }
            '\'' => {
                started = true;
                loop {
                    match chars.next()? {
                        '\'' => break,
                        c => word.push(c),
                    }
                }
            }
            '"' => {
                started = true;
                loop {
                    match chars.next()? {
                        '"' => break,
                        '\\' => match chars.next()? {
                            n @ ('"' | '\\' | '$' | '`') => word.push(n),
                            n => {
                                word.push('\\');
                                word.push(n);
                            }
                        },
                        c => word.push(c),
                    }
                }
            }
            '\\' => {
                started = true;
                word.push(chars.next()?);
            }
            c => {
                started = true;
                word.push(c);
            }
        }
    }
    if started {
        args.push(word);
    }
    Some(args)
}

/// The argv prefix for an agent: the override from its environment variable
/// (a path, optionally quoted, plus any fixed arguments), or the bare
/// executable name resolved through PATH when unset or blank.
fn agent_command(agent: Agent, override_value: Option<&str>) -> Result<Vec<String>> {
    let Some(value) = override_value.filter(|v| !v.trim().is_empty()) else {
        return Ok(vec![agent.executable().to_owned()]);
    };
    let args = split_command(value)
        .ok_or_else(|| format!("{} の引用符が閉じていません", agent.command_env()))?;
    if args.first().is_none_or(|first| first.is_empty()) {
        return Err(format!("{} にコマンドがありません", agent.command_env()));
    }
    Ok(args)
}

fn launch_args(s: &Session, fresh_id: &str, override_value: Option<&str>) -> Result<Vec<String>> {
    let mut args = agent_command(s.agent, override_value)?;
    // The instruction / resume id is always one final argv entry, never
    // spliced into the override text, so it cannot be read as shell syntax
    // or as extra flags for the agent.
    match (s.agent, s.agent_session_id.as_deref()) {
        (Agent::Claude, None) => {
            args.extend([
                "--session-id".into(),
                fresh_id.into(),
                s.instruction.clone(),
            ]);
        }
        (Agent::Claude, Some(id)) => args.extend(["--resume".into(), id.into()]),
        (Agent::Codex, Some(id)) => args.extend(["resume".into(), id.into()]),
        _ => args.push(s.instruction.clone()),
    }
    Ok(args)
}

impl Session {
    pub(crate) fn launch_dir(&self) -> &str {
        self.worktree_path.as_deref().unwrap_or(&self.project_path)
    }

    pub(super) fn launch(
        &mut self,
        start: impl FnOnce(&Session, &[String]) -> Result<()>,
    ) -> Result<()> {
        // tmux は -c のディレクトリが無いと無言で $HOME で起動する。
        // 移動・削除された作業先で resume しないよう先に止める。
        if !Path::new(self.launch_dir()).is_dir() {
            return Err(format!(
                "作業ディレクトリが見つかりません: {}",
                self.launch_dir()
            ));
        }
        // 空白だけの会話 ID は「無し」と同じ扱いにする。そのまま
        // resume すると失敗し続け、起動済みカードは直す手段がない。
        if let Some(id) = &self.agent_session_id {
            let id = id.trim();
            self.agent_session_id = (!id.is_empty()).then(|| id.to_owned());
        }
        // 作成・編集時の検証を通っていない旧データ等で指示文が
        // 空／`-` 始まりだと、自動起動で空の指示やフラグとして
        // 解釈される起動になる。resume で指示文を使わない場合
        // （Claude/Codex の会話 ID あり）だけ除いて止める。
        let resumes = matches!(
            (self.agent, &self.agent_session_id),
            (Agent::Claude | Agent::Codex, Some(_))
        );
        if !resumes
            && (self.instruction.trim().is_empty()
                || self.instruction.trim_start().starts_with('-'))
        {
            return Err("指示文が空か、先頭が - のため起動できません".into());
        }
        let mut fresh_id = None;
        let mut baseline = None;
        if self.agent_session_id.is_none() {
            match self.agent {
                Agent::Claude => fresh_id = Some(uuid::Uuid::new_v4().to_string()),
                Agent::Codex => {
                    baseline = std::env::var_os("HOME")
                        .filter(|home| !home.is_empty())
                        .map(|home| Baseline::new(PathBuf::from(home).join(".codex/sessions")))
                }
                Agent::Muse => {}
            }
        }
        let override_value = match std::env::var_os(self.agent.command_env()) {
            None => None,
            Some(value) => Some(value.into_string().map_err(|_| {
                format!("{} は UTF-8 で指定してください", self.agent.command_env())
            })?),
        };
        let args = launch_args(
            self,
            fresh_id.as_deref().unwrap_or_default(),
            override_value.as_deref(),
        )?;
        // Commit launch state only once tmux has accepted the command.
        start(self, &args)?;
        if fresh_id.is_some() {
            self.agent_session_id = fresh_id;
        }
        self.codex_baseline = baseline;
        Ok(())
    }
}

#[derive(Clone)]
pub(super) struct Baseline {
    root: PathBuf,
    files: HashSet<PathBuf>,
    started: Instant,
}

impl Baseline {
    fn new(root: PathBuf) -> Self {
        Self {
            files: rollouts(&root),
            root,
            started: Instant::now(),
        }
    }
}

fn rollouts(root: &Path) -> HashSet<PathBuf> {
    let mut files = HashSet::new();
    let mut dirs = vec![root.to_owned()];
    while let Some(dir) = dirs.pop() {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                dirs.push(entry.path());
            } else if kind.is_file()
                && entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| name.starts_with("rollout-") && name.ends_with(".jsonl"))
            {
                files.insert(entry.path());
            }
        }
    }
    files
}

fn candidate(path: &Path, cwd: &str, used: &HashSet<String>) -> Option<((u8, String), String)> {
    let line = BufReader::new(fs::File::open(path).ok()?)
        .lines()
        .next()?
        .ok()?;
    let meta: serde_json::Value = serde_json::from_str(&line).ok()?;
    let payload = &meta["payload"];
    let id = payload["id"].as_str()?;
    if meta["type"] != "session_meta" || payload["cwd"] != cwd || id.is_empty() || used.contains(id)
    {
        return None;
    }
    // Codex writes UTC ISO 8601 timestamps, so string order is time order.
    // Fall back to file mtime when the timestamp is missing.
    let key = match meta["timestamp"]
        .as_str()
        .or_else(|| payload["timestamp"].as_str())
        .filter(|t| !t.is_empty())
    {
        Some(t) => (0, t.to_owned()),
        None => {
            let modified = fs::metadata(path).ok()?.modified().ok()?;
            let nanos = modified
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            (1, format!("{nanos:032}"))
        }
    };
    Some((key, id.to_owned()))
}

pub(super) fn detect(sessions: &mut [Session]) -> bool {
    if !sessions.iter().any(|s| s.codex_baseline.is_some()) {
        return false;
    }
    let mut used: HashSet<_> = sessions
        .iter()
        .filter_map(|s| s.agent_session_id.clone())
        .collect();
    let mut dirty = false;
    for s in sessions {
        let Some(base) = &s.codex_baseline else {
            continue;
        };
        if base.started.elapsed() >= Duration::from_secs(600) {
            s.codex_baseline = None;
            continue;
        }
        if !s.started || s.agent_session_id.is_some() {
            continue;
        }
        if let Some((_, id)) = rollouts(&base.root)
            .difference(&base.files)
            .filter_map(|path| candidate(path, s.launch_dir(), &used))
            .min()
        {
            used.insert(id.clone());
            s.agent_session_id = Some(id);
            s.codex_baseline = None;
            dirty = true;
        }
    }
    dirty
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Status, Store};

    fn card(agent: Agent) -> Session {
        Session::new("title".into(), "/project".into(), "do this".into(), agent)
    }

    #[test]
    fn launch_commands() {
        let mut s = card(Agent::Claude);
        assert_eq!(
            launch_args(&s, "fresh", None).unwrap(),
            ["claude", "--session-id", "fresh", "do this"]
        );
        s.agent_session_id = Some("saved".into());
        assert_eq!(
            launch_args(&s, "", None).unwrap(),
            ["claude", "--resume", "saved"]
        );
        s.agent = Agent::Codex;
        assert_eq!(
            launch_args(&s, "", None).unwrap(),
            ["codex", "resume", "saved"]
        );
        s.agent_session_id = None;
        assert_eq!(launch_args(&s, "", None).unwrap(), ["codex", "do this"]);
        assert_eq!(
            launch_args(&card(Agent::Muse), "", None).unwrap(),
            ["muse", "do this"]
        );
        // A blank override keeps the PATH default.
        assert_eq!(
            launch_args(&s, "", Some("  ")).unwrap(),
            ["codex", "do this"]
        );
    }

    #[test]
    fn launch_command_override() {
        // Quoted path with spaces plus fixed arguments; the instruction,
        // shell metacharacters and all, stays a single final argument.
        let mut s = card(Agent::Codex);
        s.instruction = "do $(echo hi) ; \"quoted\"".into();
        assert_eq!(
            launch_args(&s, "", Some("'/opt/my tools/codex' -c model=x")).unwrap(),
            [
                "/opt/my tools/codex",
                "-c",
                "model=x",
                "do $(echo hi) ; \"quoted\""
            ]
        );
        // Resume appends after the override words too.
        s.agent_session_id = Some("saved id".into());
        assert_eq!(
            launch_args(&s, "", Some(r"/opt/my\ tools/codex")).unwrap(),
            ["/opt/my tools/codex", "resume", "saved id"]
        );
        let mut s = card(Agent::Claude);
        s.agent_session_id = Some("saved".into());
        assert_eq!(
            launch_args(&s, "", Some("\"/opt/my tools/claude\" --flag")).unwrap(),
            ["/opt/my tools/claude", "--flag", "--resume", "saved"]
        );
        s.agent_session_id = None;
        assert_eq!(
            launch_args(&s, "fresh", Some("/opt/claude")).unwrap(),
            ["/opt/claude", "--session-id", "fresh", "do this"]
        );
        assert_eq!(
            launch_args(&card(Agent::Muse), "", Some("/opt/muse --flag")).unwrap(),
            ["/opt/muse", "--flag", "do this"]
        );
        // Broken overrides are errors, not a silent PATH fallback.
        let err = launch_args(&s, "fresh", Some("'/opt/claude")).unwrap_err();
        assert!(err.contains("AGENT_KANBAN_CLAUDE_CMD"), "{err}");
        assert!(launch_args(&s, "fresh", Some("''")).is_err());
        assert!(launch_args(&s, "fresh", Some("/opt/claude\\")).is_err());
    }

    #[test]
    fn claude_commits_id_only_on_success() {
        let mut s = card(Agent::Claude);
        s.project_path = ".".into();
        assert!(s.launch(|_, _| Err("failed".into())).is_err());
        assert!(s.agent_session_id.is_none());
        let mut id = String::new();
        s.launch(|_, args| {
            id = args[2].to_owned();
            Ok(())
        })
        .unwrap();
        let uuid = uuid::Uuid::parse_str(&id).unwrap();
        assert_eq!(uuid.get_version_num(), 4);
        assert_eq!(id, uuid.to_string());
        assert_eq!(s.agent_session_id, Some(id));
    }

    #[test]
    fn launch_refuses_missing_dir_and_blank_id() {
        // 作業先が消えていると tmux は無言で $HOME で起動するため、
        // 起動せずにエラーにする（worktree 側が消えた場合も同じ）。
        let mut s = card(Agent::Claude);
        s.agent_session_id = Some("saved".into());
        let err = s.launch(|_, _| panic!("must not start")).unwrap_err();
        assert!(err.contains("作業ディレクトリが見つかりません"), "{err}");
        s.project_path = ".".into();
        s.worktree_path = Some("/nonexistent-worktree".into());
        assert!(s.launch(|_, _| panic!("must not start")).is_err());
        // 空白だけの会話 ID は無し扱いで新規起動し、新しい ID が付く。
        s.worktree_path = None;
        s.agent_session_id = Some("  ".into());
        let mut args = Vec::new();
        s.launch(|_, a| {
            args = a.to_vec();
            Ok(())
        })
        .unwrap();
        assert_eq!(args[..2], ["claude", "--session-id"]);
        assert!(s.agent_session_id.is_some_and(|id| !id.trim().is_empty()));
    }

    #[test]
    fn launch_refuses_blank_or_flag_instruction_unless_resuming() {
        for instruction in ["", "  ", "-flag"] {
            let mut s = card(Agent::Claude);
            s.project_path = ".".into();
            s.instruction = instruction.into();
            let err = s.launch(|_, _| panic!("must not start")).unwrap_err();
            assert!(err.contains("指示文"), "{err}");
        }
        // resume では指示文を渡さないので空でも起動できる。
        let mut s = card(Agent::Claude);
        s.project_path = ".".into();
        s.instruction = String::new();
        s.agent_session_id = Some("saved".into());
        let mut args = Vec::new();
        s.launch(|_, a| {
            args = a.to_vec();
            Ok(())
        })
        .unwrap();
        assert_eq!(args, ["claude", "--resume", "saved"]);
    }

    #[test]
    fn edit_resets_identity() {
        let mut s = Session::validated("title", ".", "task", Agent::Claude).unwrap();
        s.agent_session_id = Some("old".into());
        s.edit("new", ".", "next", Agent::Claude).unwrap();
        assert!(s.agent_session_id.is_some());
        s.edit("new", ".", "next", Agent::Codex).unwrap();
        assert!(s.agent_session_id.is_none());
        s.agent_session_id = Some("new".into());
        s.edit("new", "..", "next", Agent::Codex).unwrap();
        assert!(s.agent_session_id.is_none());
    }

    #[test]
    fn detect_rollouts_in_review() {
        let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let dir = root.join("2026/01/01");
        fs::create_dir_all(&dir).unwrap();
        let write = |id: &str, cwd: &str, time: &str| {
            let meta = serde_json::json!({"type":"session_meta","timestamp":time,"payload":{"id":id,"cwd":cwd}});
            fs::write(
                dir.join(format!("rollout-{id}.jsonl")),
                format!("{meta}\nbroken"),
            )
            .unwrap();
        };
        write("existing", "/work", "2025-01-01T00:00:00Z");
        let mut s = card(Agent::Codex);
        s.worktree_path = Some("/work".into());
        s.status = Status::Review;
        s.started = true;
        s.codex_baseline = Some(Baseline::new(root.clone()));
        let mut other = card(Agent::Codex);
        other.agent_session_id = Some("used".into());
        let mut store = Store::new(root.join("sessions.json"), vec![s, other]);
        write("used", "/work", "");
        write("wrong", "/project", "");
        fs::write(dir.join("rollout-bad.jsonl"), "bad\n{}").unwrap();
        assert!(!store.poll());
        write("later", "/work", "2026-01-01T00:00:00.200Z");
        write("winner", "/work", "2026-01-01T00:00:00.100Z");
        assert!(store.poll());
        assert!(store.sessions[0].codex_baseline.is_none());
        assert!(!store.poll());
        store.save().unwrap();
        assert_eq!(
            Store::load(store.path).unwrap().sessions[0]
                .agent_session_id
                .as_deref(),
            Some("winner")
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn missing_timestamp_uses_mtime_and_ids_are_claimed_once() {
        let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let mut s = card(Agent::Codex);
        s.started = true;
        s.codex_baseline = Some(Baseline::new(root.clone()));
        let mut other = card(Agent::Codex);
        other.started = true;
        other.codex_baseline = s.codex_baseline.clone();
        let mut sessions = [s, other];
        fs::create_dir(&root).unwrap();
        for (id, seconds) in [("a", 200), ("b", 100)] {
            let path = root.join(format!("rollout-{id}.jsonl"));
            let meta =
                serde_json::json!({"type":"session_meta","payload":{"id":id,"cwd":"/project"}});
            let file = fs::File::create(path).unwrap();
            serde_json::to_writer(&file, &meta).unwrap();
            file.set_modified(std::time::UNIX_EPOCH + Duration::from_secs(seconds))
                .unwrap();
        }
        assert!(detect(&mut sessions));
        assert_eq!(sessions[0].agent_session_id.as_deref(), Some("b"));
        assert_eq!(sessions[1].agent_session_id.as_deref(), Some("a"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn detection_expires() {
        let mut s = card(Agent::Codex);
        s.started = true;
        s.codex_baseline = Some(Baseline {
            root: PathBuf::new(),
            files: HashSet::new(),
            started: Instant::now() - Duration::from_secs(601),
        });
        assert!(!detect(std::slice::from_mut(&mut s)));
        assert!(s.codex_baseline.is_none());
    }
}
