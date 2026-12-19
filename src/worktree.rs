use crossterm::event::KeyCode;
use kanban::Result;
use ratatui::{
    Frame,
    layout::{Constraint::*, Layout},
    style::{Color, Stylize},
    widgets::{Block, Clear, Paragraph, Row, Table, TableState, Wrap},
};
use serde::Deserialize;
use std::process::Command;

// Keep argv parsing aligned with core/src/agent_session.rs.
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

#[derive(Deserialize)]
struct Worktree {
    id: String,
    task: String,
    branch: String,
    repo: String,
    path: String,
    base: String,
    agent: Option<String>,
    created_at: serde_json::Value,
    last_activity_at: serde_json::Value,
    dirty_files: u64,
    ahead: Option<u64>,
    behind: Option<u64>,
    merged: Option<bool>,
    exists: bool,
    stale_days: u64,
}

fn timestamp(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::Null => "-".into(),
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Number(n) => match n.as_u64() {
            // epoch秒は相対表示にする
            Some(epoch) => {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs();
                let diff = now.saturating_sub(epoch);
                match diff {
                    0..=59 => "たった今".into(),
                    60..=3599 => format!("{}分前", diff / 60),
                    3600..=86399 => format!("{}時間前", diff / 3600),
                    _ => format!("{}日前", diff / 86400),
                }
            }
            None => n.to_string(),
        },
        v => v.to_string(),
    }
}

impl Worktree {
    fn badges(&self) -> String {
        let mut tags = Vec::new();
        if !self.exists {
            tags.push("[実体消失]".into());
        }
        if self.dirty_files > 0 {
            tags.push(format!("[未コミット{}]", self.dirty_files));
        }
        match self.ahead {
            None => tags.push("[未push:追跡なし]".into()),
            Some(0) => {}
            Some(n) => tags.push(format!("[未push{n}]")),
        }
        if self.merged == Some(true) {
            tags.push("[マージ済み]".into());
        }
        tags.push(format!("[{}日]", self.stale_days));
        tags.join("")
    }
    fn detail(&self) -> String {
        let count = |n: Option<u64>| n.map_or_else(|| "-".into(), |n| n.to_string());
        format!(
            "{}  ({})\n{}\nパス  {}\nrepo  {}\nbranch  {}   base  {}\n作成者  {}   作成  {}   最終更新  {}\n未コミット {}   ahead {}   behind {}   マージ {}   実体 {}",
            self.task,
            self.id,
            self.badges(),
            self.path,
            self.repo,
            self.branch,
            self.base,
            self.agent.as_deref().unwrap_or("-"),
            timestamp(&self.created_at),
            timestamp(&self.last_activity_at),
            self.dirty_files,
            count(self.ahead),
            count(self.behind),
            match self.merged {
                Some(true) => "済",
                Some(false) => "未",
                None => "不明",
            },
            if self.exists { "あり" } else { "なし" }
        )
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum List {
    Bare(Vec<Worktree>),
    Wrapped { worktrees: Vec<Worktree> },
}

fn parse(bytes: &[u8]) -> Result<Vec<Worktree>> {
    match serde_json::from_slice(bytes).map_err(|e| {
        format!(
            "一覧のJSONが不正です: {e}\n次の一手: awt list --all --json の出力を確認してください"
        )
    })? {
        List::Bare(rows) | List::Wrapped { worktrees: rows } => Ok(rows),
    }
}

#[derive(Deserialize)]
struct Failure {
    error: Reason,
}
#[derive(Deserialize)]
struct Reason {
    message: String,
    next_action: String,
}

fn awt(args: &[&str]) -> Result<Vec<u8>> {
    let setting = std::env::var("AGENT_KANBAN_AWT_CMD").unwrap_or_default();
    let argv = split_command(if setting.trim().is_empty() {
        "awt"
    } else {
        &setting
    })
    .filter(|a| a.first().is_some_and(|s| !s.is_empty()))
    .ok_or(
        "awt コマンドが不正です\n次の一手: AGENT_KANBAN_AWT_CMD のパスと引用符を確認してください",
    )?;
    let out=Command::new(&argv[0]).args(&argv[1..]).args(args).output().map_err(|e|{
 let what=if e.kind()==std::io::ErrorKind::NotFound{"awt が見つかりません"}else{"awt を起動できません"};
 format!("{what}: {e}\n次の一手: awt をインストールし、PATH または AGENT_KANBAN_AWT_CMD を確認してください")
 })?;
    if let Ok(failure) = serde_json::from_slice::<Failure>(&out.stdout) {
        return Err(format!(
            "{}\n次の一手: {}",
            failure.error.message, failure.error.next_action
        ));
    }
    if !out.status.success() {
        return Err(format!(
            "awt {}: {} {}\n次の一手: awt doctor で状態を確認してください",
            out.status,
            String::from_utf8_lossy(&out.stderr),
            String::from_utf8_lossy(&out.stdout)
        ));
    }
    Ok(out.stdout)
}

#[derive(Default)]
pub struct Tab {
    rows: Vec<Worktree>,
    state: TableState,
    detail: bool,
    confirm: bool,
    error: Option<String>,
}

impl Tab {
    pub fn reload(&mut self) {
        let index = self.state.selected().unwrap_or_default();
        self.detail = false;
        self.confirm = false;
        self.error = None;
        self.rows = awt(&["list", "--all", "--json"])
            .and_then(|v| parse(&v))
            .unwrap_or_else(|e| {
                self.error = Some(e);
                vec![]
            });
        self.state
            .select(self.rows.len().checked_sub(1).map(|last| last.min(index)));
    }

    // true returns to the board.
    pub fn key(&mut self, key: KeyCode) -> bool {
        use KeyCode::*;
        if self.confirm {
            match key {
                Char('y') => {
                    self.confirm = false;
                    if let Some(i) = self.state.selected() {
                        if self.rows[i].id.trim().is_empty() || self.rows[i].id.starts_with('-') {
                            self.error =
                                Some("不正なIDです。awt doctor で状態を確認してください".into());
                            return false;
                        }
                        match awt(&["release", &self.rows[i].id, "--json"]) {
                            Ok(_) => self.reload(),
                            Err(e) => self.error = Some(e),
                        }
                    }
                }
                Esc | Char('n') | Char('q') => self.confirm = false,
                _ => {}
            }
            return false;
        }
        self.error.take_if(|_| !self.rows.is_empty());
        match key {
            Esc if self.detail => self.detail = false,
            Esc | Char('q') => return true,
            Char('r') => self.reload(),
            _ if self.rows.is_empty() => {}
            Char('d') => self.confirm = true,
            Enter | Char('o') => self.detail = true,
            Down | Char('j') if !self.detail => self.state.select(Some(
                (self.state.selected().unwrap_or_default() + 1).min(self.rows.len() - 1),
            )),
            Up | Char('k') if !self.detail => self.state.select_previous(),
            _ => {}
        }
        false
    }

    pub fn draw(&mut self, f: &mut Frame) {
        let [top, body, footer] = Layout::vertical([Length(1), Min(0), Length(1)]).areas(f.area());
        f.render_widget(Paragraph::new(" カンバン [worktree]").yellow().bold(), top);
        let hint = if self.detail {
            " Esc 一覧"
        } else {
            " j/k ↑↓ 選択  Enter 詳細  o パス"
        };
        f.render_widget(
            Paragraph::new(format!("{hint}  d 片付け  r 再読込  q カンバン")).cyan(),
            footer,
        );
        let selected = self.state.selected().map(|i| &self.rows[i]);
        if let Some(err) = &self.error {
            f.render_widget(
                Paragraph::new(err.as_str())
                    .red()
                    .wrap(Wrap { trim: false })
                    .block(Block::bordered().title(" awt エラー  r 再読込 / q カンバン ")),
                body,
            );
        } else if let Some(row) = selected {
            if self.detail {
                f.render_widget(
                    Paragraph::new(row.detail())
                        .wrap(Wrap { trim: false })
                        .block(Block::bordered().title(" 詳細 ")),
                    body,
                );
            } else {
                let rows = self.rows.iter().map(|w| {
                    Row::new([
                        w.task.clone(),
                        w.branch.clone(),
                        w.badges(),
                        w.agent.clone().unwrap_or_else(|| "-".into()),
                        timestamp(&w.last_activity_at),
                    ])
                });
                let table = Table::new(rows, [Fill(2), Fill(2), Fill(5), Length(10), Length(20)])
                    .header(Row::new(["タスク", "ブランチ", "状態", "作成者", "最終更新"]).bold())
                    .row_highlight_style(ratatui::style::Style::default().bg(Color::Blue))
                    .highlight_symbol("▶ ");
                f.render_stateful_widget(table, body, &mut self.state);
            }
            if self.confirm {
                let [_, dialog, _] = Layout::vertical([Fill(1), Length(8), Fill(1)]).areas(body);
                f.render_widget(Clear, dialog);
                f.render_widget(
                    Paragraph::new(format!(
                        "{}  ({})\n{}\n{}",
                        row.task,
                        row.id,
                        row.path,
                        row.badges()
                    ))
                    .wrap(Wrap { trim: false })
                    .block(Block::bordered().title(" 片付けますか？ y 実行 / n・Esc 中止 "))
                    .yellow(),
                    dialog,
                );
            }
        } else {
            f.render_widget(Paragraph::new(" 管理中の worktree はありません"), body);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const DATA: &str = r#"[{"id":"wt1","task":"テスト","repo":"/repo","path":"/repo/wt1","agent":null,"branch":"feature","base":"main","created_at":123,"last_activity_at":"2026-12-19","dirty_files":2,"ahead":null,"behind":null,"merged":null,"exists":false,"stale_days":5}]"#;
    #[test]
    fn list_shapes_and_badges() {
        for json in [DATA.to_owned(), format!(r#"{{"worktrees":{DATA}}}"#)] {
            let mut w = parse(json.as_bytes()).unwrap().pop().unwrap();
            assert_eq!(w.badges(), "[実体消失][未コミット2][未push:追跡なし][5日]");
            w.exists = true;
            w.dirty_files = 0;
            w.ahead = Some(3);
            w.merged = Some(true);
            assert_eq!(w.badges(), "[未push3][マージ済み][5日]");
            w.ahead = Some(0);
            assert_eq!(w.badges(), "[マージ済み][5日]");
        }
        assert!(parse(b"[{}]").is_err());
    }
    #[test]
    fn confirm_locks_selection_and_can_cancel() {
        use KeyCode::*;
        let mut tab = super::Tab {
            rows: parse(DATA.as_bytes()).unwrap(),
            ..Default::default()
        };
        tab.rows.extend(parse(DATA.as_bytes()).unwrap());
        tab.state.select(Some(0));
        tab.key(Down);
        tab.key(Enter);
        tab.key(Char('d'));
        tab.key(Up);
        tab.key(Enter);
        assert!(tab.confirm);
        assert_eq!(tab.state.selected(), Some(1));
        assert!(!tab.key(Esc));
        assert!(!tab.confirm && tab.detail);
        assert!(!tab.key(Esc));
        assert!(tab.key(Esc));
    }
    #[test]
    fn quoted_command() {
        assert_eq!(
            split_command(r#""/my tools/awt" --arg 'two words'"#).unwrap(),
            ["/my tools/awt", "--arg", "two words"]
        );
        assert!(split_command("'oops").is_none());
    }
}
