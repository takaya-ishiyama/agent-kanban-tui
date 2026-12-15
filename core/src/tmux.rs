use crate::{Reason, Result, Session, run};
use std::process::Command;

pub fn detect(log: &str) -> Option<Reason> {
    let line = log.trim().lines().next_back()?.trim().to_lowercase();
    if ["error:", "fatal:", "panic:", "エラー:", "api error"]
        .iter()
        .any(|p| line.starts_with(p))
    {
        Some(Reason::Error)
    } else if [
        "[y/n]",
        "(y/n)",
        "[y/n]?",
        "?",
        "？",
        "❯",
        ">",
        "allow once",
        "yes, proceed",
    ]
    .iter()
    .any(|p| line.ends_with(p))
    {
        Some(Reason::Waiting)
    } else {
        None
    }
}

fn cmd() -> Command {
    let mut c = Command::new("tmux");
    c.args(["-L", "agent-kanban"]);
    c
}

pub fn start(s: &Session) -> Result<()> {
    let dir = s.worktree_path.as_ref().unwrap_or(&s.project_path);
    // Multiple argv entries avoid tmux's single-command shell evaluation.
    run(cmd().args([
        "new-session",
        "-d",
        "-s",
        &s.id,
        "-c",
        dir,
        "--",
        s.agent.executable(),
        &s.instruction,
    ]))
    .map(drop)
}

pub fn capture(id: &str) -> Result<String> {
    run(cmd().args(["capture-pane", "-p", "-S", "-40", "-t", &format!("={id}:")]))
}

pub fn signal(id: &str, pause: bool) -> Result<()> {
    let pid = run(cmd().args([
        "display-message",
        "-p",
        "-t",
        &format!("={id}:"),
        "#{pane_pid}",
    ]))?
    .parse::<u32>()
    .map_err(|e| e.to_string())?;
    if pid <= 1 {
        return Err("Invalid pane PID".into());
    }
    run(Command::new("kill").args([if pause { "-STOP" } else { "-CONT" }, &pid.to_string()]))
        .map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn prompt() {
        assert_eq!(detect("output\nContinue? [Y/n]\n"), Some(Reason::Waiting));
        assert_eq!(detect("許可しますか？"), Some(Reason::Waiting));
    }
    #[test]
    fn errors() {
        assert_eq!(detect("Fatal: failed"), Some(Reason::Error));
        assert_eq!(detect("error: old\nworking"), None);
        assert_eq!(detect(""), None);
    }
}
