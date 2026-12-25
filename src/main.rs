mod ui;
mod worktree;

use crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEventKind, KeyModifiers,
    MouseButton, MouseEvent, MouseEventKind,
};
use crossterm::execute;
use kanban::{Agent, Board, LANES, Result, Status, Store, tmux};
use ratatui::layout::Rect;
use std::io::{self, stdout};
use std::time::{Duration, Instant};

#[derive(PartialEq)]
enum Mode {
    Board,
    Worktree,
    Help,
    Search,
    Form(Option<usize>),
    Instruction(usize),
    Detail(usize),
}

struct App {
    board: Board,
    trees: worktree::Tab,
    mode: Mode,
    fields: [String; 3],
    deps: Vec<String>,
    candidates: Vec<String>,
    dep_cursor: usize,
    field: usize,
    agent: Agent,
    notice: String,
    columns: [Rect; 5],
    hits: Vec<(Rect, usize)>,
    hover: Option<usize>,
    drag: Option<usize>,
    dirty: bool,
}

impl App {
    fn new(store: Store) -> Self {
        let mut board = Board::new(store);
        board.reset_view();
        Self {
            board,
            trees: Default::default(),
            mode: Mode::Board,
            fields: Default::default(),
            deps: vec![],
            candidates: vec![],
            dep_cursor: 0,
            field: 0,
            agent: Agent::Claude,
            notice: String::new(),
            columns: Default::default(),
            hits: Vec::new(),
            hover: None,
            drag: None,
            dirty: false,
        }
    }

    fn open_form(&mut self, edit: Option<usize>) {
        let all = &self.board.store.sessions;
        self.deps = edit.map(|i| all[i].depends_on.clone()).unwrap_or_default();
        self.candidates = all
            .iter()
            .enumerate()
            .filter(|(i, s)| Some(*i) != edit && !s.sample && s.status != Status::Archived)
            .map(|(_, s)| s.id.clone())
            .collect();
        for id in &self.deps {
            if !self.candidates.contains(id) && !edit.is_some_and(|i| all[i].id == *id) {
                self.candidates.push(id.clone());
            }
        }
        self.dep_cursor = 0;
        self.field = 0;
        self.mode = Mode::Form(edit);
    }

    fn flush(&mut self) -> Result<()> {
        if self.dirty {
            self.board.store.save()?;
            self.dirty = false;
        }
        Ok(())
    }

    fn tick(&mut self) -> Result<()> {
        let selected = self.board.selected();
        self.dirty |= self.board.store.poll();
        if let Some(i) = selected {
            self.board.focus(i);
        }
        self.board.keep_focus();
        if let Mode::Detail(i) = self.mode {
            let s = &mut self.board.store.sessions[i];
            if s.started && !s.sample && !matches!(s.status, Status::Running | Status::Attention) {
                s.log = tmux::capture(&s.id).unwrap_or_else(|e| e);
            }
        }
        self.flush()
    }

    fn change(&mut self, i: usize, status: Status) -> Result<()> {
        self.board.store.sessions[i].transition(status)?;
        self.dirty = true;
        self.board.focus(i);
        self.board.keep_focus();
        self.mode = Mode::Board;
        self.flush()
    }

    fn key(&mut self, key: KeyCode) -> Result<bool> {
        use KeyCode::*;
        self.notice.clear();
        self.hover = None;
        self.drag = None;
        let b = &mut self.board;
        match self.mode {
            Mode::Worktree => {
                if self.trees.key(key) {
                    self.mode = Mode::Board;
                }
            }
            Mode::Help => self.mode = Mode::Board,
            Mode::Search => {
                match key {
                    Esc => {
                        b.query.clear();
                        self.mode = Mode::Board;
                    }
                    Enter => self.mode = Mode::Board,
                    Char(c) => b.query.push(c),
                    Backspace => {
                        b.query.pop();
                    }
                    _ => {}
                }
                b.reset_view();
            }
            Mode::Form(edit) => match key {
                Esc => self.mode = edit.map_or(Mode::Board, Mode::Detail),
                Enter if edit.is_some() => {
                    let i = edit.unwrap();
                    let [title, path, task] = self.fields.each_ref().map(|x| x.trim());
                    b.store
                        .validate_dependencies(&b.store.sessions[i].id, &self.deps)?;
                    b.store.sessions[i].edit(title, path, task, self.agent)?;
                    b.store.sessions[i].depends_on.clone_from(&self.deps);
                    self.dirty = true;
                    self.mode = Mode::Detail(i);
                    self.flush()?;
                }
                Up | Char('k') if self.field == 4 => {
                    self.dep_cursor = self.dep_cursor.saturating_sub(1)
                }
                Down | Char('j') if self.field == 4 => {
                    self.dep_cursor =
                        (self.dep_cursor + 1).min(self.candidates.len().saturating_sub(1))
                }
                Char(' ') if self.field == 4 => {
                    if let Some(id) = self.candidates.get(self.dep_cursor) {
                        if self.deps.contains(id) {
                            self.deps.retain(|d| d != id);
                        } else {
                            self.deps.push(id.clone());
                        }
                    }
                }
                Tab | Down => self.field = (self.field + 1) % 5,
                BackTab | Up => self.field = (self.field + 4) % 5,
                Enter if self.field < 3 => self.field += 1,
                Enter => {
                    b.add(&self.fields, self.agent, &self.deps)?;
                    self.mode = Mode::Board;
                }
                Left | Right | Char(' ') if self.field == 3 => {
                    self.agent = match (key, self.agent) {
                        (Left, Agent::Claude) => Agent::Codex,
                        (Left, Agent::Codex) => Agent::Muse,
                        (Left, Agent::Muse) => Agent::Claude,
                        (_, Agent::Claude) => Agent::Muse,
                        (_, Agent::Muse) => Agent::Codex,
                        (_, Agent::Codex) => Agent::Claude,
                    };
                }
                Char(c) if self.field < 3 => self.fields[self.field].push(c),
                Backspace if self.field < 3 => {
                    self.fields[self.field].pop();
                }
                _ => {}
            },
            Mode::Instruction(i) => match key {
                Esc => self.mode = Mode::Detail(i),
                Enter if !self.fields[0].trim().is_empty() => {
                    let s = &mut b.store.sessions[i];
                    let status = s.status;
                    s.send_instruction(&self.fields[0])?;
                    self.dirty |= status != s.status;
                    b.focus(i);
                    self.mode = Mode::Detail(i);
                    self.flush()?;
                    self.notice = "送信しました".into();
                }
                Char(c) => self.fields[0].push(c),
                Backspace => {
                    self.fields[0].pop();
                }
                _ => {}
            },
            Mode::Detail(i) => match key {
                Char('e')
                    if b.store.sessions[i].status == Status::Todo
                        && b.store.sessions[i].started
                        && !b.store.sessions[i].sample =>
                {
                    self.notice =
                        "起動済みのため編集できません。指示の変更は追加指示（i）で送ってください"
                            .into();
                }
                Char('e') if b.store.sessions[i].status == Status::Todo => {
                    let s = &b.store.sessions[i];
                    self.fields = [
                        s.title.clone(),
                        s.project_path.clone(),
                        s.instruction.clone(),
                    ];
                    self.agent = s.agent;
                    self.open_form(Some(i));
                }
                Char('i') if b.store.sessions[i].started && !b.store.sessions[i].sample => {
                    self.fields[0].clear();
                    self.mode = Mode::Instruction(i);
                }
                Esc | Char('q') | Enter => self.mode = Mode::Board,
                Char(c @ '1'..='5') => self.change(i, LANES[c as usize - '1' as usize])?,
                Char('a') => self.change(i, Status::Archived)?,
                Char('p') => {
                    let paused = b.store.sessions[i].status == Status::Paused;
                    self.change(
                        i,
                        if paused {
                            Status::Running
                        } else {
                            Status::Paused
                        },
                    )?;
                }
                _ => {}
            },
            Mode::Board => match key {
                Char('w') => {
                    self.mode = Mode::Worktree;
                    // Standard git is the tab's source of truth; seed it
                    // with the cards' project paths (and cwd).
                    let mut seeds: Vec<String> = b
                        .store
                        .sessions
                        .iter()
                        .flat_map(|s| {
                            std::iter::once(s.project_path.clone()).chain(s.worktree_path.clone())
                        })
                        .collect();
                    if let Ok(cwd) = std::env::current_dir() {
                        seeds.push(cwd.to_string_lossy().into_owned());
                    }
                    self.trees.reload(&seeds);
                }
                Char('q') => return Ok(true),
                Char('h') | Left => b.move_col(-1),
                Char('l') | Right | Tab => b.move_col(1),
                Char('k') | Up => b.row[b.col] = b.row[b.col].saturating_sub(1),
                Char('j') | Down => b.row[b.col] += 1,
                Char('?') => self.mode = Mode::Help,
                Char('/') => self.mode = Mode::Search,
                Esc => {
                    b.query.clear();
                    b.filter = 0;
                    b.reset_view();
                }
                Char('f') => {
                    b.filter = (b.filter + 1) % 4;
                    b.reset_view();
                }
                Char('r') => {
                    self.flush()?;
                    self.board.store = Store::load(self.board.store.path.clone())?;
                    self.board.reset_view();
                    self.tick()?;
                }
                Char('n') => {
                    self.fields = Default::default();
                    self.open_form(None);
                }
                Enter => {
                    if let Some(i) = b.selected() {
                        self.mode = Mode::Detail(i);
                        self.tick()?;
                    } else {
                        self.notice = "選択できるカードがありません".into();
                    }
                }
                _ => {}
            },
        }
        Ok(false)
    }

    fn mouse(&mut self, m: MouseEvent) -> Result<()> {
        if self.mode != Mode::Board {
            return Ok(());
        }
        let inside =
            |r: &Rect| (r.x..r.right()).contains(&m.column) && (r.y..r.bottom()).contains(&m.row);
        self.hover = self.hits.iter().find(|(r, _)| inside(r)).map(|x| x.1);
        let target = self.columns.iter().position(inside);
        match m.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                self.drag = self.hover;
                if let Some(i) = self.hover {
                    self.board.focus(i);
                }
            }
            MouseEventKind::Up(MouseButton::Left) => {
                if let (Some(i), Some(col)) = (self.drag.take(), target)
                    && self.board.store.sessions[i].lane() != LANES[col]
                {
                    self.change(i, LANES[col])?;
                }
            }
            MouseEventKind::ScrollDown | MouseEventKind::ScrollUp => {
                // Scrolling an empty column must not strand focus there.
                if let Some(c) = target.filter(|&c| !self.board.cards(c).is_empty()) {
                    let b = &mut self.board;
                    b.col = c;
                    let delta = if m.kind == MouseEventKind::ScrollDown {
                        1
                    } else {
                        -1
                    };
                    b.offset[c] = b.offset[c].saturating_add_signed(delta);
                    b.row[c] = b.offset[c];
                }
            }
            _ => {}
        }
        Ok(())
    }
}

fn run(app: &mut App, terminal: &mut ratatui::DefaultTerminal) -> io::Result<()> {
    let mut next = Instant::now();
    loop {
        if Instant::now() >= next {
            if let Err(e) = app.tick() {
                app.notice = e;
            }
            next = Instant::now() + Duration::from_secs(1);
        }
        terminal.draw(|f| ui::draw(f, app))?;
        if !event::poll(next.saturating_duration_since(Instant::now()))? {
            continue;
        }
        let result = match event::read()? {
            Event::Key(k) if k.kind != KeyEventKind::Release => {
                if k.code == KeyCode::Char('c') && k.modifiers.contains(KeyModifiers::CONTROL) {
                    Ok(true)
                } else {
                    app.key(k.code)
                }
            }
            Event::Mouse(m) => app.mouse(m).map(|_| false),
            _ => continue,
        };
        match result {
            Ok(true) => return app.flush().map_err(io::Error::other),
            Err(e) => app.notice = e,
            _ => {}
        }
    }
}

fn main() -> io::Result<()> {
    let seed = std::env::args().any(|a| a == "--seed");
    let mut app = App::new(Store::open(seed).map_err(io::Error::other)?);
    let mut terminal = ratatui::init();
    let result = execute!(stdout(), EnableMouseCapture).and_then(|_| run(&mut app, &mut terminal));
    let cleanup = execute!(stdout(), DisableMouseCapture);
    ratatui::restore();
    result.and(cleanup)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edit_multiple_dependencies_and_cancel() {
        use KeyCode::{Char, Down, Esc, Tab};
        let mut store = Store {
            path: Default::default(),
            sessions: vec![],
        };
        store.seed();
        for s in &mut store.sessions[..3] {
            s.sample = false;
        }
        let ids: Vec<_> = store.sessions[1..3].iter().map(|s| s.id.clone()).collect();
        store.sessions[0].depends_on = vec![ids[0].clone()];
        let mut app = App::new(store);
        app.mode = Mode::Detail(0);
        app.key(Char('e')).unwrap();
        assert_eq!(app.candidates, ids);
        for key in [Tab, Tab, Tab, Tab, Down, Char(' ')] {
            app.key(key).unwrap();
        }
        assert_eq!(app.deps, ids);
        app.key(Char(' ')).unwrap();
        assert_eq!(app.deps, ids[..1]);
        app.key(Char('k')).unwrap();
        app.key(Char(' ')).unwrap();
        app.key(Esc).unwrap();
        assert_eq!(app.board.store.sessions[0].depends_on, ids[..1]);
    }

    #[test]
    fn detail_actions_and_cancel() {
        use KeyCode::{Char, Enter, Esc};
        let mut store = Store {
            path: Default::default(),
            sessions: vec![],
        };
        store.seed();
        let mut app = App::new(store);
        app.mode = Mode::Detail(0);
        app.key(Char('e')).unwrap();
        assert!(matches!(app.mode, Mode::Form(Some(0))));
        assert_eq!(app.fields[0], app.board.store.sessions[0].title);
        app.key(Char('x')).unwrap();
        app.key(Esc).unwrap();
        app.key(Char('i')).unwrap();
        assert!(matches!(app.mode, Mode::Detail(0)));
        let s = &mut app.board.store.sessions[0];
        assert_ne!(s.title, app.fields[0]);
        s.status = Status::Running;
        s.sample = false;
        s.started = true;
        app.key(Char('e')).unwrap();
        app.key(Char('i')).unwrap();
        app.key(Enter).unwrap();
        assert!(matches!(app.mode, Mode::Instruction(0)));
        app.key(Esc).unwrap();
        assert!(matches!(app.mode, Mode::Detail(0)));
    }

    #[test]
    fn started_card_cannot_go_back_to_todo_or_edit() {
        use KeyCode::Char;
        let mut store = Store {
            path: Default::default(),
            sessions: vec![kanban::Session::new(
                "a".into(),
                "/p".into(),
                "t".into(),
                Agent::Codex,
            )],
        };
        store.sessions[0].started = true;
        store.sessions[0].status = Status::Running;
        let mut app = App::new(store);
        app.mode = Mode::Detail(0);
        // 詳細の 1（未着手）は拒否され、状態は変わらない。
        let err = app.key(Char('1')).unwrap_err();
        assert!(err.contains("未着手には戻せません"), "{err}");
        assert_eq!(app.board.store.sessions[0].status, Status::Running);
        // 旧データ等で未着手にいる起動済みは e で理由が出て編集に入らない。
        app.board.store.sessions[0].status = Status::Todo;
        app.key(Char('e')).unwrap();
        assert!(matches!(app.mode, Mode::Detail(0)));
        assert!(app.notice.contains("起動済みのため編集できません"));
    }

    #[test]
    fn filter_open_and_search() {
        let mut store = Store {
            path: Default::default(),
            sessions: Vec::new(),
        };
        store.seed();
        let mut app = App::new(store);
        use KeyCode::{Char, Enter, Esc};
        app.key(Char('f')).unwrap();
        app.key(Enter).unwrap();
        assert!(matches!(app.mode, Mode::Detail(3)));
        for key in [Esc, Char('/'), Char('c'), Char('i'), Enter] {
            app.key(key).unwrap();
        }
        assert_eq!(app.board.selected(), Some(4));
    }

    #[test]
    fn empty_columns_are_skipped_but_still_receive_cards() {
        use KeyCode::{Char, Enter, Tab};
        let path = std::env::temp_dir().join(format!("kanban-nav-{}", std::process::id()));
        let mut store = Store {
            path: path.clone(),
            sessions: vec![
                kanban::Session::new("a".into(), "/p".into(), "t".into(), Agent::Codex),
                kanban::Session::new("b".into(), "/p".into(), "t".into(), Agent::Codex),
            ],
        };
        store.sessions[1].status = Status::Done;
        let mut app = App::new(store);
        // l / Tab jump over the three empty middle columns, then wrap.
        app.key(Char('l')).unwrap();
        assert_eq!(app.board.col, 4);
        app.key(Tab).unwrap();
        assert_eq!(app.board.col, 0);
        app.key(Char('h')).unwrap();
        assert_eq!(app.board.col, 4);
        app.key(Char('h')).unwrap();
        assert_eq!(app.board.col, 0);
        // Enter always opens a card from a focused column.
        app.key(Enter).unwrap();
        assert!(matches!(app.mode, Mode::Detail(0)));
        // Moving into an empty column (detail key 3 = 要対応) still works,
        // and focus follows the card there.
        app.key(Char('3')).unwrap();
        assert_eq!(app.board.store.sessions[0].status, Status::Attention);
        assert_eq!(app.board.col, 2);
        assert_eq!(app.board.selected(), Some(0));
        // Archiving that card empties the column; focus is pulled back to
        // a column with cards instead of stranding on the empty one.
        app.key(Enter).unwrap();
        app.key(Char('a')).unwrap();
        assert_eq!(app.board.col, 4);
        assert_eq!(app.board.selected(), Some(1));
        std::fs::remove_file(path).unwrap();
    }
}
