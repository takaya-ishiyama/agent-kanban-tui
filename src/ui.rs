use super::{App, LANES, Mode, Status};
use kanban::{Reason, Session, links, now};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Style, Stylize},
    text::Line,
    widgets::{Block, BorderType, Paragraph, Wrap},
};

const RED: Color = Color::Rgb(255, 130, 122);
const AMBER: Color = Color::Rgb(255, 180, 95);
const MUTED: Color = Color::Rgb(160, 173, 195);
const KEYS: &str =
    " hjkl/矢印 選択  Tab 次列  Enter 詳細  n 追加  f 絞込  / 検索  r 再読込  ? ヘルプ  q 終了";
const HELP: &str = "
  h/l ←/→ 列移動（空の列は飛ばす）    j/k ↑/↓ カード移動    Tab 次列
  Enter 詳細    n 追加    r JSON再読込    w worktree    q 終了
  f すべて → 要対応 → 実行中 → レビュー可
  / 検索    Enter 確定    Esc 解除
  クリック 選択    ホイール スクロール    ドラッグ 状態変更

  詳細で e 未着手を編集    i 起動済みに追加指示
  詳細で 1〜5 列変更    p 一時停止・再開    a アーカイブ
  実行中への移動でエージェントを起動します。
  完了・アーカイブでもプロセスは終了しません。

  任意のキーで戻る";

fn color(s: Status) -> Color {
    match s {
        Status::Attention => RED,
        Status::Running => Color::Rgb(118, 175, 255),
        Status::Review => Color::Rgb(106, 220, 177),
        Status::Paused => AMBER,
        _ => MUTED,
    }
}

fn panel(title: &str) -> Block<'_> {
    Block::bordered()
        .border_type(BorderType::Rounded)
        .title(title)
}

fn summary(sessions: &[Session]) -> String {
    let mut total = 0;
    let mut counts = [0; 5];
    let mut errors = 0;
    for s in sessions {
        if s.status != Status::Archived {
            total += 1;
            if let Some(i) = LANES.iter().position(|&v| v == s.status) {
                counts[i] += 1;
            }
            if s.status == Status::Attention && s.attention_reason == Some(Reason::Error) {
                errors += 1;
            }
        }
    }
    format!(
        " 要対応 {}件（返答待ち {} / エラー停止 {}）   実行中 {}件   完了 {}/{}",
        counts[2],
        counts[2] - errors,
        errors,
        counts[1],
        counts[4],
        total
    )
}

fn card(f: &mut Frame, area: Rect, s: &Session, all: &[Session], selected: bool, hover: bool) {
    let accent = if s.attention_reason == Some(Reason::Waiting) {
        AMBER
    } else {
        color(s.status)
    };
    let title = if s.sample {
        format!("例 {}", s.title)
    } else {
        s.title.clone()
    };
    let mut block = panel(&title).border_style(Style::default().fg(accent));
    let bg = if selected {
        block = block.border_type(BorderType::Thick);
        Color::Rgb(41, 59, 87)
    } else if hover {
        Color::Rgb(37, 44, 61)
    } else {
        Color::Rgb(23, 29, 41)
    };
    let project = s.project_path.rsplit('/').next().unwrap_or_default();
    let end = if s.status == Status::Done {
        s.updated_at
    } else {
        now()
    };
    let minutes = end.saturating_sub(s.created_at) / 60;
    let lines = vec![
        Line::from(format!("{project} · {}", s.agent.executable())),
        Line::from(s.branch.as_str()).fg(MUTED),
        Line::from(format!(
            "{}  {}分",
            s.dependency_wait(all).unwrap_or(s.badge()),
            minutes
        ))
        .fg(accent),
        Line::from(links(s)),
    ];
    f.render_widget(Paragraph::new(lines).block(block).bg(bg), area);
}

fn board(f: &mut Frame, area: Rect, app: &mut App) {
    let b = &mut app.board;
    app.columns = Layout::horizontal([Constraint::Ratio(1, 5); 5]).areas(area);
    let capacity = usize::from(area.height.saturating_sub(1) / 6).max(1);
    for (c, lane) in LANES.iter().enumerate() {
        let col = app.columns[c];
        b.fit(c, capacity);
        let cards = b.cards(c);
        let title = format!(" {}  {}", lane.label(), cards.len());
        let header = Paragraph::new(title).bold().fg(color(*lane));
        let header = if b.col == c {
            header.reversed()
        } else {
            header
        };
        f.render_widget(
            header,
            Rect::new(col.x, col.y, col.width, col.height.min(1)),
        );
        for (n, &i) in cards.iter().skip(b.offset[c]).take(capacity).enumerate() {
            let y = col.y + 1 + n as u16 * 6;
            if y >= col.bottom() {
                break;
            }
            let rect = Rect::new(col.x, y, col.width, 6.min(col.bottom() - y));
            let selected = b.col == c && b.row[c] == b.offset[c] + n;
            card(
                f,
                rect,
                &b.store.sessions[i],
                &b.store.sessions,
                selected,
                app.hover == Some(i),
            );
            app.hits.push((rect, i));
        }
    }
}

fn dependency_label(all: &[Session], id: &str) -> String {
    all.iter().find(|s| s.id == id).map_or_else(
        || format!("不明 ({id})"),
        |s| format!("{} [{}]", s.title, s.status.label()),
    )
}

fn detail(f: &mut Frame, area: Rect, s: &Session, all: &[Session]) {
    use Constraint::*;
    let [info, log, attach] = Layout::vertical([Percentage(40), Min(3), Length(3)]).areas(area);
    let deps = if s.depends_on.is_empty() {
        String::new()
    } else {
        format!(
            "依存先: {}\n",
            s.depends_on
                .iter()
                .map(|id| dependency_label(all, id))
                .collect::<Vec<_>>()
                .join("、")
        )
    };
    let body = format!(
        "{} · {} · {} · {}\n{deps}{}\n\n{}",
        s.dependency_wait(all).unwrap_or(s.badge()),
        s.agent.executable(),
        s.branch,
        links(s),
        s.project_path,
        s.instruction
    );
    f.render_widget(
        Paragraph::new(body)
            .block(panel(&s.title))
            .wrap(Wrap { trim: false }),
        info,
    );
    let lines: Vec<_> = s.log.lines().collect();
    let start = lines
        .len()
        .saturating_sub(log.height.saturating_sub(2) as usize);
    f.render_widget(
        Paragraph::new(lines[start..].join("\n")).block(panel(" ログ末尾 ")),
        log,
    );
    let command = if !s.sample && s.started && s.id.bytes().all(|x| x.is_ascii_hexdigit()) {
        format!("tmux -L agent-kanban attach -t ={}", s.id)
    } else {
        "未起動またはサンプル".into()
    };
    f.render_widget(
        Paragraph::new(command).block(panel(" 別端末から接続 ")),
        attach,
    );
}

pub fn draw(f: &mut Frame, app: &mut App) {
    use Constraint::*;
    let area = f.area();
    f.render_widget(
        Block::default().bg(Color::Rgb(13, 17, 25)).fg(Color::White),
        area,
    );
    if app.mode == Mode::Worktree {
        return app.trees.draw(f);
    }
    let [top, filter, body, footer] =
        Layout::vertical([Length(1), Length(1), Min(0), Length(1)]).areas(area);
    f.render_widget(
        Paragraph::new(format!(
            " [カンバン] worktree(w)  {}",
            summary(&app.board.store.sessions)
        ))
        .bold()
        .fg(AMBER),
        top,
    );
    let name = app.board.filter_status().map_or("すべて", Status::label);
    let cursor = if app.mode == Mode::Search { "▏" } else { "" };
    f.render_widget(
        Paragraph::new(format!(" {name}   / {}{cursor}", app.board.query)).fg(MUTED),
        filter,
    );
    app.hits.clear();
    let detail_hint;
    let hint = match app.mode {
        Mode::Worktree => unreachable!(),
        Mode::Board | Mode::Search => {
            board(f, body, app);
            if app.mode == Mode::Search {
                " Enter 確定  Esc 解除"
            } else {
                KEYS
            }
        }
        Mode::Help => {
            f.render_widget(
                Paragraph::new(HELP).block(panel(" agent-kanban-tui ")),
                body,
            );
            ""
        }
        Mode::Detail(i) => {
            detail(
                f,
                body,
                &app.board.store.sessions[i],
                &app.board.store.sessions,
            );
            let s = &app.board.store.sessions[i];
            let edit = if s.status == Status::Todo {
                " e 編集 "
            } else {
                ""
            };
            let send = if s.started && !s.sample {
                " i 追加指示 "
            } else {
                ""
            };
            detail_hint = format!(
                "{edit}{send} 1 未着手  2 実行・起動  3 要対応  4 レビュー可  5 完了  p 停止/再開  a アーカイブ  Esc 戻る"
            );
            &detail_hint
        }
        Mode::Instruction(i) => {
            let [info, input] = Layout::vertical([Min(0), Length(3)]).areas(body);
            detail(
                f,
                info,
                &app.board.store.sessions[i],
                &app.board.store.sessions,
            );
            let line = Line::from(format!("{}▏", app.fields[0]));
            let offset = line
                .width()
                .saturating_sub(input.width.saturating_sub(2) as usize);
            f.render_widget(
                Paragraph::new(line)
                    .scroll((0, offset as u16))
                    .block(panel("追加指示"))
                    .fg(AMBER),
                input,
            );
            " Enter 送信  Esc 取消"
        }
        Mode::Form(edit) => {
            let areas: [Rect; 5] =
                Layout::vertical([Length(3), Length(3), Min(3), Length(3), Length(7)]).areas(body);
            let active = app.field == 4;
            let start =
                (app.dep_cursor + 1).saturating_sub(areas[4].height.saturating_sub(2) as usize);
            let rows = app
                .candidates
                .iter()
                .enumerate()
                .skip(start)
                .take(5)
                .map(|(i, id)| {
                    let mark = if app.deps.contains(id) { "x" } else { " " };
                    let label = dependency_label(&app.board.store.sessions, id);
                    let row = Line::from(format!("[{mark}] {label}"));
                    if active && app.dep_cursor == i {
                        row.fg(AMBER).reversed()
                    } else {
                        row
                    }
                })
                .collect::<Vec<_>>();
            let list =
                Paragraph::new(rows).block(panel("依存先（Tabで移動・↑↓/jk 選択・Space 切替）"));
            f.render_widget(if active { list.fg(AMBER) } else { list }, areas[4]);
            for (i, label) in ["タイトル", "プロジェクトパス", "指示文", "エージェント"]
                .iter()
                .enumerate()
            {
                let value = app
                    .fields
                    .get(i)
                    .map_or(app.agent.executable(), String::as_str);
                let field = Paragraph::new(value)
                    .block(panel(label))
                    .wrap(Wrap { trim: false });
                f.render_widget(
                    if app.field == i {
                        field.fg(AMBER)
                    } else {
                        field
                    },
                    areas[i],
                );
            }
            if edit.is_some() {
                " 編集  Tab/↑↓ 項目  ←→ エージェント選択  Enter 保存  Esc 取消"
            } else {
                " Tab/↑↓ 項目  ←→ エージェント選択  Enter 次へ・最後に登録  Esc 取消"
            }
        }
    };
    let text = if app.notice.is_empty() {
        hint
    } else {
        &app.notice
    };
    f.render_widget(Paragraph::new(text).fg(AMBER), footer);
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};

    #[test]
    fn renders_five_lanes_and_samples() {
        let mut store = kanban::Store {
            path: Default::default(),
            sessions: vec![],
        };
        store.seed();
        let mut app = App::new(store);
        let mut terminal = Terminal::new(TestBackend::new(160, 30)).unwrap();
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        let buf = terminal.backend().buffer();
        let text: String = buf.content().iter().map(|c| c.symbol()).collect();
        let text = text.replace(' ', "");
        for lane in LANES {
            assert!(text.contains(lane.label()));
        }
        assert!(text.contains("PR#185"));
        assert_eq!(app.hits.len(), 7);
    }
}
