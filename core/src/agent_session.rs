use crate::{Agent, Result, Session};
use std::{
    collections::HashSet,
    fs,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

fn launch_args<'a>(s: &'a Session, fresh_id: &'a str) -> Vec<&'a str> {
    let exe = s.agent.executable();
    match (s.agent, s.agent_session_id.as_deref()) {
        (Agent::Claude, None) => vec![exe, "--session-id", fresh_id, &s.instruction],
        (Agent::Claude, Some(id)) => vec![exe, "--resume", id],
        (Agent::Codex, Some(id)) => vec![exe, "resume", id],
        _ => vec![exe, &s.instruction],
    }
}

impl Session {
    pub(crate) fn launch_dir(&self) -> &str {
        self.worktree_path.as_deref().unwrap_or(&self.project_path)
    }

    pub(super) fn launch(
        &mut self,
        start: impl FnOnce(&Session, &[&str]) -> Result<()>,
    ) -> Result<()> {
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
        // Commit launch state only once tmux has accepted the command.
        start(
            self,
            &launch_args(self, fresh_id.as_deref().unwrap_or_default()),
        )?;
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
            launch_args(&s, "fresh"),
            ["claude", "--session-id", "fresh", "do this"]
        );
        s.agent_session_id = Some("saved".into());
        assert_eq!(launch_args(&s, ""), ["claude", "--resume", "saved"]);
        s.agent = Agent::Codex;
        assert_eq!(launch_args(&s, ""), ["codex", "resume", "saved"]);
        s.agent_session_id = None;
        assert_eq!(launch_args(&s, ""), ["codex", "do this"]);
        assert_eq!(launch_args(&card(Agent::Muse), ""), ["muse", "do this"]);
    }

    #[test]
    fn claude_commits_id_only_on_success() {
        let mut s = card(Agent::Claude);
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
        let mut store = Store {
            path: root.join("sessions.json"),
            sessions: vec![s, other],
        };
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
