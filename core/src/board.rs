use crate::{Agent, LANES, Result, Session, Status, Store};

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

    /// Move column focus one step, skipping columns with no visible
    /// cards, so focus never lands where Enter would open nothing.
    /// Stays put when every column is empty. Moving a card into an
    /// empty column is unaffected: that goes through the detail keys
    /// (1-5) or mouse drag, not through focus.
    pub fn move_col(&mut self, delta: isize) {
        let nonempty = std::array::from_fn(|c| !self.cards(c).is_empty());
        self.col = next_nonempty_col(self.col, delta, nonempty);
    }

    /// Pull focus back to a column with cards after the focused column
    /// emptied out (its last card archived, moved away under a filter,
    /// or auto-moved by the monitor). No-op while focus is on a card or
    /// when the whole board is empty.
    pub fn keep_focus(&mut self) {
        if self.cards(self.col).is_empty()
            && let Some(col) = (0..5).find(|&c| !self.cards(c).is_empty())
        {
            self.col = col;
        }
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

    pub fn add(&mut self, fields: &[String; 3], agent: Agent, deps: &[String]) -> Result<()> {
        let [title, path, task] = fields.each_ref().map(|x| x.trim());
        let mut s = Session::validated(title, path, task, agent)?;
        self.store.validate_dependencies(&s.id, deps)?;
        s.depends_on = deps.to_vec();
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

/// The next column with cards when stepping `delta` (+1 / -1) from
/// `col`, wrapping around and skipping empty columns. Returns `col`
/// itself when no other column has cards (including all-empty).
pub fn next_nonempty_col(col: usize, delta: isize, nonempty: [bool; 5]) -> usize {
    for step in 1..=5 {
        let next = (col as isize + delta * step).rem_euclid(5) as usize;
        if nonempty[next] {
            return next;
        }
    }
    col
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

    #[test]
    fn column_focus_skips_empty_columns() {
        // Pure stepping: skip empties, wrap, stay when nothing to move to.
        let nonempty = [true, false, false, true, false];
        assert_eq!(next_nonempty_col(0, 1, nonempty), 3);
        assert_eq!(next_nonempty_col(3, 1, nonempty), 0);
        assert_eq!(next_nonempty_col(0, -1, nonempty), 3);
        assert_eq!(next_nonempty_col(3, -1, nonempty), 0);
        // Starting from an empty column still finds the next card.
        assert_eq!(next_nonempty_col(1, 1, nonempty), 3);
        assert_eq!(next_nonempty_col(2, -1, nonempty), 0);
        // One nonempty column, or none: focus stays.
        assert_eq!(
            next_nonempty_col(2, 1, [false, false, true, false, false]),
            2
        );
        assert_eq!(next_nonempty_col(2, -1, [false; 5]), 2);

        // On a real board, emptiness follows the search/filter view.
        let mut store = Store {
            path: Default::default(),
            sessions: vec![
                Session::new("a".into(), "/p".into(), "t".into(), Agent::Codex),
                Session::new("b".into(), "/p".into(), "t".into(), Agent::Codex),
            ],
        };
        store.sessions[1].status = Status::Done;
        let mut board = Board::new(store);
        board.move_col(1);
        assert_eq!(board.col, 4);
        assert_eq!(board.selected(), Some(1));
        board.move_col(1);
        assert_eq!(board.col, 0);
        board.move_col(-1);
        assert_eq!(board.col, 4);
        // A query matching only the Todo card makes Done count as empty.
        board.query = "a".into();
        board.move_col(1);
        assert_eq!(board.col, 0);
        assert_eq!(board.selected(), Some(0));
        // keep_focus rescues focus left on an emptied column.
        board.query.clear();
        board.col = 2;
        board.keep_focus();
        assert_eq!(board.col, 0);
        board.col = 4;
        board.keep_focus();
        assert_eq!(board.col, 4);
    }
}
