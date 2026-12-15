use crate::{Agent, LANES, Result, Session, Status, Store, git};
use std::fs;

pub struct Board {
    pub store: Store,
    pub col: usize,
    pub row: [usize; 5],
    pub offset: [usize; 5],
    pub query: String,
    pub filter: usize,
}

impl Board {
    pub fn new(store: Store) -> Self {
        Self {
            store,
            col: 0,
            row: [0; 5],
            offset: [0; 5],
            query: String::new(),
            filter: 0,
        }
    }

    pub fn filter_status(&self) -> Option<Status> {
        use Status::*;
        [None, Some(Attention), Some(Running), Some(Review)][self.filter]
    }

    pub fn cards(&self, col: usize) -> Vec<usize> {
        let q = self.query.trim().to_lowercase();
        self.store
            .sessions
            .iter()
            .enumerate()
            .filter_map(|(i, s)| {
                if s.lane() != LANES[col] || self.filter_status().is_some_and(|v| s.status != v) {
                    return None;
                }
                let matches = q.is_empty()
                    || format!(
                        "{} {} {} {} {} {}",
                        s.title,
                        s.project_path,
                        s.branch,
                        s.agent.executable(),
                        s.instruction,
                        links(s)
                    )
                    .to_lowercase()
                    .contains(&q);
                matches.then_some(i)
            })
            .collect()
    }

    pub fn selected(&self) -> Option<usize> {
        self.cards(self.col).get(self.row[self.col]).copied()
    }

    pub fn focus(&mut self, index: usize) {
        for col in 0..5 {
            if let Some(row) = self.cards(col).iter().position(|&i| i == index) {
                self.col = col;
                self.row[col] = row;
                break;
            }
        }
    }

    pub fn reset_view(&mut self) {
        self.row.fill(0);
        self.offset.fill(0);
        self.col = (0..5).find(|&c| !self.cards(c).is_empty()).unwrap_or(0);
    }

    pub fn fit(&mut self, col: usize, capacity: usize) {
        let len = self.cards(col).len();
        let row = self.row[col].min(len.saturating_sub(1));
        self.row[col] = row;
        self.offset[col] = self.offset[col]
            .min(len.saturating_sub(capacity))
            .clamp((row + 1).saturating_sub(capacity), row);
    }

    pub fn add(&mut self, fields: &[String; 3], agent: Agent) -> Result<()> {
        let [title, path, task] = fields.each_ref().map(|x| x.trim());
        let dir = fs::canonicalize(path).map_err(|e| e.to_string())?;
        if !dir.is_dir() || title.is_empty() || task.is_empty() || task.starts_with('-') {
            return Err(
                "タイトル・ディレクトリ・指示文（先頭の - は不可）を確認してください".into(),
            );
        }
        let mut s = Session::new(
            title.into(),
            dir.to_string_lossy().into_owned(),
            task.into(),
            agent,
        );
        s.branch = git::branch(&s.project_path).unwrap_or_default();
        self.store.sessions.insert(0, s);
        if let Err(e) = self.store.save() {
            self.store.sessions.remove(0);
            return Err(e);
        }
        self.query.clear();
        self.filter = 0;
        self.reset_view();
        Ok(())
    }
}

pub fn links(s: &Session) -> String {
    format!(
        "{} {}",
        s.issue_number.map(|v| format!("#{v}")).unwrap_or_default(),
        s.pr_number.map(|v| format!("PR#{v}")).unwrap_or_default()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seed_filter_scroll_and_pause() {
        let mut store =
            Store::load(std::env::temp_dir().join(uuid::Uuid::new_v4().to_string())).unwrap();
        store.seed();
        store.seed();
        let mut board = Board::new(store);
        assert_eq!(board.store.sessions.len(), 7);
        board.filter = 1;
        board.reset_view();
        assert_eq!(board.col, 2);
        board.row[2] = 1;
        board.fit(2, 1);
        assert_eq!(board.offset[2], 1);
        let i = board.selected().unwrap();
        assert_eq!(board.store.sessions[i].badge(), "エラー停止");
        board.store.sessions[i].transition(Status::Paused).unwrap();
        board.filter = 0;
        board.query = "CACHE".into();
        board.reset_view();
        assert_eq!(board.col, 1);
        assert_eq!(board.selected(), Some(i));
    }
}
