mod ui;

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
    Help,
    Search,
    New,
    Detail(usize),
}

struct App {
    board: Board,
    mode: Mode,
    fields: [String; 3],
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
            mode: Mode::Board,
            fields: Default::default(),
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
            Mode::New => match key {
                Esc => self.mode = Mode::Board,
                Tab | Down => self.field = (self.field + 1) % 4,
                BackTab | Up => self.field = (self.field + 3) % 4,
                Enter if self.field < 3 => self.field += 1,
                Enter => {
                    b.add(&self.fields, self.agent)?;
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
            Mode::Detail(i) => match key {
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
                Char('q') => return Ok(true),
                Char('h') | Left => b.col = (b.col + 4) % 5,
                Char('l') | Right | Tab => b.col = (b.col + 1) % 5,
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
                    self.field = 0;
                    self.mode = Mode::New;
                }
                Enter => {
                    if let Some(i) = b.selected() {
                        self.mode = Mode::Detail(i);
                        self.tick()?;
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
                if let Some(c) = target {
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
}
