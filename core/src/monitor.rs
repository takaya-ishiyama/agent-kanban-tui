use super::{Agent, Reason, Session, Status, tmux};
use std::time::{Duration, Instant};

#[derive(Clone, Default)]
pub(super) struct Monitor {
    first_poll: Option<Instant>,
    unchanged_since: Option<Instant>,
}

fn classify(agent: Agent, log: &str) -> (Option<Reason>, bool) {
    let mut prompt = false;
    let mut busy = false;
    let mut reason = None;
    let mut checked_response = false;
    let mut checked_tail = false;
    for line in log.lines().rev().take(15).map(str::trim) {
        let lower = line.to_ascii_lowercase();
        busy |= lower.contains("working (") || lower.contains("esc to interrupt");
        if checked_response {
            continue;
        }
        let codex = line.contains("Ask Codex to do anything");
        let claude = line.starts_with('❯') || line.contains("? for shortcuts");
        let input = match agent {
            Agent::Codex => codex,
            Agent::Claude => claude,
            Agent::Muse => codex || claude,
        };
        if input {
            prompt = true;
            if line != "❯" {
                reason = reason.or_else(|| tmux::detect(line));
            }
            continue;
        }
        if line.is_empty() || line.chars().all(|c| matches!(c, '─' | '━' | '-')) {
            continue;
        }
        // Check the last line and the response immediately above the input area.
        if !checked_tail || prompt {
            checked_tail = true;
            reason = reason.or_else(|| tmux::detect(line));
            checked_response = prompt;
        }
    }
    (reason, prompt && !busy)
}

impl Session {
    pub fn observe(&mut self, log: String) -> bool {
        self.observe_at(log, Instant::now())
    }

    fn observe_at(&mut self, log: String, time: Instant) -> bool {
        // Starting a replacement tmux pane clears the previous capture.
        if self.log.is_empty() && !log.is_empty() {
            self.monitor = Monitor::default();
        }
        let first = *self.monitor.first_poll.get_or_insert(time);
        let changed = log != self.log;
        if changed {
            self.log = log;
            self.last_activity_at = super::now();
            self.monitor.unchanged_since = Some(time);
        }
        let since = *self.monitor.unchanged_since.get_or_insert(time);
        let ready = self.started
            && time.duration_since(first) >= Duration::from_secs(30)
            && time.duration_since(since) >= Duration::from_secs(10);
        if !changed && !ready {
            return false;
        }
        let (reason, idle) = classify(self.agent, &self.log);
        if let Some(reason) = reason {
            if self.attention_reason != Some(reason) {
                self.change(Status::Attention, Some(reason));
                return true;
            }
        } else if ready && idle {
            self.change(Status::Review, None);
            return true;
        } else if changed && self.status == Status::Attention {
            self.change(Status::Running, None);
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn review_requires_warmup_and_ten_quiet_seconds() {
        for (agent, prompt) in [
            (
                Agent::Codex,
                "› Ask Codex to do anything\n100% context left",
            ),
            (Agent::Claude, "❯"),
            (Agent::Claude, "? for shortcuts"),
            (Agent::Muse, "❯\n───\n? for shortcuts"),
        ] {
            let mut s = Session::new("test".into(), "/tmp".into(), "task".into(), agent);
            s.started = true;
            s.change(Status::Running, None);
            let start = Instant::now();
            let poll = |s: &mut Session, msg: &str, seconds| {
                s.observe_at(
                    format!("{msg}\n───\n{prompt}"),
                    start + Duration::from_secs(seconds),
                )
            };
            poll(&mut s, "done", 0);
            assert!(!poll(&mut s, "done", 29));
            assert_eq!(s.status, Status::Running);
            poll(&mut s, "Continue?", 30);
            assert!(!poll(&mut s, "Continue?", 45));
            assert_eq!(s.attention_reason, Some(Reason::Waiting));
            poll(&mut s, "finished", 46);
            assert!(!poll(&mut s, "finished", 55));
            assert!(poll(&mut s, "finished", 56));
            assert_eq!(s.status, Status::Review);
            s.send_with("again", |_, _| Ok(())).unwrap();
            assert_eq!(s.status, Status::Running);
            assert!(!poll(&mut s, "finished", 57));
        }
    }

    #[test]
    fn blocked_or_missing_prompt() {
        assert_eq!(
            classify(Agent::Claude, "❯ old question?\nDone\n❯"),
            (None, true)
        );
        let old = format!("❯\n{}", "output\n".repeat(15));
        assert_eq!(classify(Agent::Claude, &old), (None, false));
        for log in ["Working (1m)\n❯", "❯\nesc to interrupt", "done"] {
            assert_eq!(classify(Agent::Claude, log), (None, false));
        }
        assert_eq!(
            classify(Agent::Codex, "Error: failed\nAsk Codex to do anything").0,
            Some(Reason::Error)
        );
    }
}
