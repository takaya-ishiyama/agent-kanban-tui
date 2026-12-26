use crate::{Reason, Result, Session, Status, Store};
use std::collections::HashSet;

impl Store {
    pub fn validate_dependencies(&self, id: &str, deps: &[String]) -> Result<()> {
        let mut stack = Vec::new();
        for dep in deps {
            if dep == id {
                return Err("自分自身には依存できません".into());
            }
            let target = self
                .sessions
                .iter()
                .find(|s| s.id == *dep)
                .ok_or_else(|| format!("依存先が存在しません: {dep}"))?;
            stack.push(target);
        }
        let mut seen = HashSet::new();
        while let Some(target) = stack.pop() {
            if target.id == id {
                return Err("循環依存になるため保存できません".into());
            }
            if seen.insert(&target.id) {
                stack.extend(
                    target
                        .depends_on
                        .iter()
                        .filter_map(|next| self.sessions.iter().find(|s| s.id == *next)),
                );
            }
        }
        Ok(())
    }

    pub(crate) fn start_ready(&mut self) -> bool {
        self.start_with(|s| s.transition(Status::Running))
    }

    fn start_with(&mut self, mut start: impl FnMut(&mut Session) -> Result<()>) -> bool {
        let mut dirty = false;
        for i in 0..self.sessions.len() {
            if self.sessions[i].ready(&self.sessions) {
                let s = &mut self.sessions[i];
                if let Err(e) = start(s) {
                    s.log = format!("自動起動に失敗しました: {e}");
                    s.change(Status::Attention, Some(Reason::Error));
                }
                dirty = true;
            }
        }
        dirty
    }
}

impl Session {
    fn ready(&self, all: &[Session]) -> bool {
        self.status == Status::Todo
            && !self.started
            && !self.sample
            && !self.depends_on.is_empty()
            && self.dependency_wait(all).is_none()
    }

    pub fn dependency_wait(&self, all: &[Session]) -> Option<&'static str> {
        if self.status != Status::Todo || self.started {
            return None;
        }
        if self.in_deadlocked_cycle(all) {
            return Some("循環依存");
        }
        let (mut missing, mut archived, mut waiting) = (false, false, false);
        for id in &self.depends_on {
            match all.iter().find(|s| s.id == *id).map(|s| s.status) {
                Some(Status::Review | Status::Done) => {}
                Some(Status::Attention) => return Some("依存先が要対応"),
                Some(Status::Archived) => archived = true,
                None => missing = true,
                _ => waiting = true,
            }
        }
        // アーカイブ済み依存先は二度と充足しないので、待てば
        // 進む通常の依存待ちとは区別する。
        if missing {
            Some("依存先が不明")
        } else if archived {
            Some("依存先がアーカイブ")
        } else if waiting {
            Some("依存待ち")
        } else {
            None
        }
    }

    /// 保存時検証をすり抜けた循環（GUI/TUI 同時編集のマージや
    /// 手編集 JSON）で無言で詰まらないよう検出する。循環の輪の
    /// 中に起動済み・未着手以外のカードがあればそちらが進み
    /// 得るので、全員が未着手・未起動の輪だけを詰まりとみなす。
    fn in_deadlocked_cycle(&self, all: &[Session]) -> bool {
        let mut stack: Vec<&str> = self.depends_on.iter().map(String::as_str).collect();
        let mut seen = HashSet::new();
        while let Some(id) = stack.pop() {
            if id == self.id {
                return true;
            }
            match all
                .iter()
                .find(|s| s.id == id && s.status == Status::Todo && !s.started)
            {
                Some(target) if seen.insert(id) => {
                    stack.extend(target.depends_on.iter().map(String::as_str))
                }
                _ => {}
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Agent;
    use Status::*;
    fn card(id: &str, status: Status, deps: &[&str]) -> Session {
        let mut s = Session::new(id.into(), "/tmp".into(), "task".into(), Agent::Claude);
        s.id = id.into();
        s.status = status;
        s.depends_on = deps.iter().map(|d| d.to_string()).collect();
        s
    }
    #[test]
    fn validate_edges() {
        let db = Store::new(
            Default::default(),
            vec![
                card("a", Todo, &[]),
                card("b", Todo, &["a"]),
                card("c", Todo, &["b"]),
            ],
        );
        for target in ["a", "b", "c", "missing"] {
            assert!(db.validate_dependencies("a", &[target.into()]).is_err());
        }
        assert!(
            db.validate_dependencies("c", &["a".into(), "b".into()])
                .is_ok()
        );
    }
    #[test]
    fn readiness() {
        let mut s = card("c", Todo, &["a", "b"]);
        let mut all = [card("a", Review, &[]), card("b", Done, &[])];
        assert!(s.ready(&all));
        assert!(!s.ready(&all[..1]));
        for status in [Running, Todo, Attention, Paused, Archived] {
            all[0].status = status;
            assert!(!s.ready(&all));
        }
        all[0].status = Review;
        for status in [Running, Attention, Paused, Archived, Review, Done] {
            s.status = status;
            assert!(!s.ready(&all));
        }
        s.status = Todo;
        s.started = true;
        assert!(!s.ready(&all));
        s.started = false;
        s.sample = true;
        assert!(!s.ready(&all));
        assert!(!card("x", Todo, &[]).ready(&all));
    }
    #[test]
    fn wait_labels_distinguish_dead_ends() {
        // 同時編集のマージ等で生じた循環は「依存待ち」のまま無言で
        // 詰まらせず、循環と分かる表示にする。ただし循環相手が
        // 既に起動していれば進み得るので通常の依存待ち。
        let a = card("a", Todo, &["b"]);
        let b = card("b", Todo, &["a"]);
        assert_eq!(a.dependency_wait(&[a.clone(), b.clone()]), Some("循環依存"));
        let mut running_b = b.clone();
        running_b.status = Running;
        running_b.started = true;
        assert_eq!(a.dependency_wait(&[a.clone(), running_b]), Some("依存待ち"));
        // 自己依存（手編集 JSON 等）も循環。
        let selfish = card("s", Todo, &["s"]);
        assert_eq!(
            selfish.dependency_wait(std::slice::from_ref(&selfish)),
            Some("循環依存")
        );
        // アーカイブ済み依存先は二度と充足しないので、通常の
        // 依存待ちと区別して知らせる。
        let c = card("c", Todo, &["d"]);
        assert_eq!(
            c.dependency_wait(&[card("d", Archived, &[])]),
            Some("依存先がアーカイブ")
        );
    }
    #[test]
    fn failure_stops_retries() {
        let mut db = Store::new(
            Default::default(),
            vec![card("a", Review, &[]), card("b", Todo, &["a"])],
        );
        assert!(db.start_with(|_| Err("failed".into())));
        let b = &db.sessions[1];
        assert_eq!(b.status, Attention);
        assert_eq!(b.attention_reason, Some(Reason::Error));
        assert!(b.log.contains("failed"));
        assert!(!db.start_with(|_| panic!()));
    }
}
