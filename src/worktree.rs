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

/// Metadata from awt, when it is available. This is an overlay only:
/// the list itself always comes from standard git.
#[derive(Deserialize, Clone)]
struct AwtMeta {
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

#[derive(Clone, Default)]
struct WtRow {
    path: String,
    repo: String,
    branch: Option<String>,
    head: String,
    detached: bool,
    locked: bool,
    prunable: bool,
    dirty_files: Option<u64>,
    ahead: Option<u64>,
    behind: Option<u64>,
    last_commit_at: Option<u64>,
    awt: Option<AwtMeta>,
}

impl WtRow {
    fn title(&self) -> String {
        if let Some(m) = &self.awt {
            return m.task.clone();
        }
        self.branch.clone().unwrap_or_else(|| {
            std::path::Path::new(&self.path)
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| self.path.clone())
        })
    }
    fn branch_label(&self) -> String {
        match (&self.branch, self.detached) {
            (Some(b), _) => b.clone(),
            (None, true) => format!("(detached {})", &self.head[..self.head.len().min(7)]),
            (None, false) => "-".into(),
        }
    }
    fn badges(&self) -> String {
        let mut tags = Vec::new();
        if self.awt.as_ref().is_some_and(|m| !m.exists) {
            tags.push("[実体消失]".into());
        }
        if let Some(n) = self.dirty_files.filter(|n| *n > 0) {
            tags.push(format!("[未コミット{n}]"));
        }
        match self.ahead {
            Some(n) if n > 0 => tags.push(format!("[未push{n}]")),
            _ => {}
        }
        if self.awt.as_ref().and_then(|m| m.merged) == Some(true) {
            tags.push("[マージ済み]".into());
        }
        if self.locked {
            tags.push("[ロック]".into());
        }
        if self.prunable {
            tags.push("[prunable]".into());
        }
        if let Some(m) = &self.awt {
            tags.push(format!("[{}日]", m.stale_days));
            tags.push("[awt]".into());
        }
        tags.join("")
    }
    fn last_update(&self) -> String {
        if let Some(m) = &self.awt {
            return timestamp(&m.last_activity_at);
        }
        match self.last_commit_at {
            Some(epoch) => timestamp(&serde_json::Value::from(epoch)),
            None => "-".into(),
        }
    }
    fn detail(&self) -> String {
        let count = |n: Option<u64>| n.map_or_else(|| "-".into(), |n| n.to_string());
        let mut s = format!(
            "{}\n{}\nパス  {}\nrepo  {}\nbranch  {}   HEAD  {}\n未コミット {}   ahead {}   behind {}   最終コミット {}",
            self.title(),
            self.badges(),
            self.path,
            self.repo,
            self.branch_label(),
            &self.head[..self.head.len().min(12)],
            count(self.dirty_files),
            count(self.ahead),
            count(self.behind),
            self.last_update(),
        );
        if let Some(m) = &self.awt {
            s += &format!(
                "\nawt管理  id {}   base {}   作成者 {}   作成 {}   マージ {}   実体 {}",
                m.id,
                m.base,
                m.agent.as_deref().unwrap_or("-"),
                timestamp(&m.created_at),
                match m.merged {
                    Some(true) => "済",
                    Some(false) => "未",
                    None => "不明",
                },
                if m.exists { "あり" } else { "なし" }
            );
        }
        s
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum List {
    Bare(Vec<AwtMeta>),
    Wrapped { worktrees: Vec<AwtMeta> },
}

fn parse_awt(bytes: &[u8]) -> Result<Vec<AwtMeta>> {
    match serde_json::from_slice(bytes).map_err(|e| format!("awt一覧のJSONが不正です: {e}"))?
    {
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

/// Run awt if available. Absence is not an error for listing; callers
/// decide whether a failure matters (release) or not (metadata overlay).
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
    let out = Command::new(&argv[0])
        .args(&argv[1..])
        .args(args)
        .output()
        .map_err(|e| format!("awt を起動できません: {e}"))?;
    if let Ok(failure) = serde_json::from_slice::<Failure>(&out.stdout) {
        return Err(format!(
            "{}\n次の一手: {}",
            failure.error.message, failure.error.next_action
        ));
    }
    if !out.status.success() {
        return Err(format!(
            "awt {}: {} {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim(),
            String::from_utf8_lossy(&out.stdout).trim()
        ));
    }
    Ok(out.stdout)
}

fn git(dir: &str, args: &[&str]) -> Result<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .map_err(|e| format!("git を起動できません: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Parse `git worktree list --porcelain`. The first entry is the main
/// checkout; it is returned too so callers can use it as the repo path,
/// but the tab does not list it as a removable worktree.
fn parse_porcelain(text: &str) -> Vec<WtRow> {
    let mut rows = Vec::new();
    let mut cur: Option<WtRow> = None;
    for line in text.lines().chain([""]) {
        if line.is_empty() {
            if let Some(r) = cur.take() {
                rows.push(r);
            }
            continue;
        }
        let (key, value) = line.split_once(' ').unwrap_or((line, ""));
        match key {
            "worktree" => {
                cur = Some(WtRow {
                    path: value.to_owned(),
                    ..Default::default()
                })
            }
            "HEAD" => {
                if let Some(r) = &mut cur {
                    r.head = value.to_owned();
                }
            }
            "branch" => {
                if let Some(r) = &mut cur {
                    r.branch = Some(
                        value
                            .strip_prefix("refs/heads/")
                            .unwrap_or(value)
                            .to_owned(),
                    );
                }
            }
            "detached" => {
                if let Some(r) = &mut cur {
                    r.detached = true;
                }
            }
            "locked" => {
                if let Some(r) = &mut cur {
                    r.locked = true;
                }
            }
            "prunable" => {
                if let Some(r) = &mut cur {
                    r.prunable = true;
                }
            }
            _ => {}
        }
    }
    rows
}

fn normalize(path: &str) -> String {
    std::fs::canonicalize(path)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| path.to_owned())
}

/// Fill in state that standard git can answer for one worktree.
fn enrich(row: &mut WtRow) {
    if let Ok(status) = git(&row.path, &["status", "--porcelain"]) {
        row.dirty_files = Some(status.lines().filter(|l| !l.is_empty()).count() as u64);
    }
    if let Ok(counts) = git(
        &row.path,
        &["rev-list", "--left-right", "--count", "@{upstream}...HEAD"],
    ) {
        let mut it = counts
            .split_whitespace()
            .filter_map(|n| n.parse::<u64>().ok());
        if let (Some(behind), Some(ahead)) = (it.next(), it.next()) {
            row.behind = Some(behind);
            row.ahead = Some(ahead);
        }
    }
    if let Ok(epoch) = git(&row.path, &["log", "-1", "--format=%ct"]) {
        row.last_commit_at = epoch.trim().parse().ok();
    }
}

/// Merge awt metadata onto git rows by path. Awt rows with no matching
/// git worktree (e.g. the directory vanished) are appended so they stay
/// visible and releasable through awt.
fn merge(mut rows: Vec<WtRow>, metas: Vec<AwtMeta>) -> Vec<WtRow> {
    for meta in metas {
        let key = normalize(&meta.path);
        if let Some(row) = rows.iter_mut().find(|r| normalize(&r.path) == key) {
            // Git state wins where git could answer; awt fills the gaps.
            row.dirty_files = row.dirty_files.or(Some(meta.dirty_files));
            row.ahead = row.ahead.or(meta.ahead);
            row.behind = row.behind.or(meta.behind);
            row.awt = Some(meta);
        } else {
            rows.push(WtRow {
                path: meta.path.clone(),
                repo: meta.repo.clone(),
                branch: Some(meta.branch.clone()),
                dirty_files: Some(meta.dirty_files),
                ahead: meta.ahead,
                behind: meta.behind,
                awt: Some(meta),
                ..Default::default()
            });
        }
    }
    rows
}

fn remove(row: &WtRow) -> Result<()> {
    if let Some(meta) = &row.awt {
        // awt-managed: keep awt's safety checks.
        if meta.id.trim().is_empty() || meta.id.starts_with('-') {
            return Err("不正なIDです。awt doctor で状態を確認してください".into());
        }
        awt(&["release", &meta.id, "--json"])?;
        return Ok(());
    }
    // Plain git worktree: refuse when dirty, never auto --force.
    // A vanished directory (prunable) has nothing to check; let
    // `git worktree remove` clear the registration (it still refuses
    // locked worktrees with its own message).
    if std::path::Path::new(&row.path).exists() {
        let status = git(&row.path, &["status", "--porcelain"])?;
        let dirty = status.lines().filter(|l| !l.is_empty()).count();
        if dirty > 0 {
            return Err(format!(
                "未コミットの変更が{dirty}件あるため片付けを中止しました\n次の一手: {} でコミットするか、変更を退避してから再実行してください",
                row.path
            ));
        }
    }
    // A detached HEAD keeps its commits only through this worktree:
    // removing it would strand commits no branch or tag reaches.
    // Branch worktrees are safe either way, the branch ref remains.
    if row.detached && !row.head.is_empty() {
        let refs = git(
            &row.repo,
            &[
                "for-each-ref",
                "--contains",
                &row.head,
                "--format=%(refname)",
            ],
        )?;
        if refs.trim().is_empty() {
            // A vanished directory cannot be switched in; branch the
            // stranded HEAD from the main checkout instead.
            let next = if std::path::Path::new(&row.path).exists() {
                format!(
                    "{} でブランチを作ってから再実行してください（git switch -c <名前>）",
                    row.path
                )
            } else {
                format!(
                    "{} で git branch <名前> {} としてから再実行してください",
                    row.repo, row.head
                )
            };
            return Err(format!(
                "detached HEAD のコミットがどのブランチ・タグからも辿れないため片付けを中止しました\n次の一手: {next}"
            ));
        }
    }
    git(&row.repo, &["worktree", "remove", &row.path]).map(|_| ())
}

#[derive(Default)]
pub struct Tab {
    rows: Vec<WtRow>,
    seeds: Vec<String>,
    state: TableState,
    detail: bool,
    confirm: bool,
    error: Option<String>,
    note: Option<String>,
}

impl Tab {
    /// `seeds` are directories that may belong to repositories worth
    /// monitoring (card project paths, cwd). Standard git is the source
    /// of truth; awt metadata is overlaid when awt is available.
    pub fn reload(&mut self, seeds: &[String]) {
        if !seeds.is_empty() {
            self.seeds = seeds.to_vec();
        }
        let index = self.state.selected().unwrap_or_default();
        self.detail = false;
        self.confirm = false;
        self.error = None;
        self.note = None;

        // Awt is optional. Only complain when the user explicitly
        // configured a command and it failed; plain absence is silent.
        let metas = match awt(&["list", "--all", "--json"]).and_then(|v| parse_awt(&v)) {
            Ok(m) => m,
            Err(e) => {
                if std::env::var_os("AGENT_KANBAN_AWT_CMD").is_some() {
                    self.note = Some(format!("awtメタデータ取得失敗（git情報のみ表示）: {e}"));
                }
                Vec::new()
            }
        };

        // Discover repositories from seeds, plus awt-known repos so
        // awt-managed worktrees show even without a card pointing there.
        let mut seeds = self.seeds.clone();
        seeds.extend(metas.iter().map(|m| m.repo.clone()));
        let mut seen_repos = Vec::new();
        let mut rows = Vec::new();
        let mut seed_errors = Vec::new();
        for seed in &seeds {
            let common = match git(
                seed,
                &["rev-parse", "--path-format=absolute", "--git-common-dir"],
            ) {
                Ok(c) => c.trim().to_owned(),
                Err(e) => {
                    seed_errors.push(e);
                    continue;
                }
            };
            if seen_repos.contains(&common) {
                continue;
            }
            seen_repos.push(common);
            match git(seed, &["worktree", "list", "--porcelain"]) {
                Ok(text) => {
                    let mut found = parse_porcelain(&text);
                    if found.is_empty() {
                        continue;
                    }
                    let main = found.remove(0); // main checkout: not listed
                    for mut row in found {
                        row.repo = main.path.clone();
                        enrich(&mut row);
                        rows.push(row);
                    }
                }
                Err(e) => seed_errors.push(e),
            }
        }
        self.rows = merge(rows, metas);
        if self.rows.is_empty() && !seed_errors.is_empty() {
            self.error = Some(format!(
                "対象リポジトリが見つかりません\n{}",
                seed_errors[0]
            ));
        }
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
                        let row = self.rows[i].clone();
                        match remove(&row) {
                            Ok(()) => self.reload(&[]),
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
            Char('r') => self.reload(&[]),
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
        let note = self.note.as_deref().unwrap_or_default();
        f.render_widget(
            Paragraph::new(format!("{hint}  d 片付け  r 再読込  q カンバン {note}")).cyan(),
            footer,
        );
        let selected = self.state.selected().map(|i| &self.rows[i]);
        if let Some(err) = &self.error {
            f.render_widget(
                Paragraph::new(err.as_str())
                    .red()
                    .wrap(Wrap { trim: false })
                    .block(Block::bordered().title(" エラー  r 再読込 / q カンバン ")),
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
                        w.title(),
                        w.branch_label(),
                        w.badges(),
                        w.awt
                            .as_ref()
                            .and_then(|m| m.agent.clone())
                            .unwrap_or_else(|| "-".into()),
                        w.last_update(),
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
                let how = if row.awt.is_some() {
                    "awt release で片付けます"
                } else {
                    "git worktree remove で片付けます（未コミットがあれば中止）"
                };
                f.render_widget(
                    Paragraph::new(format!(
                        "{}  {}\n{}\n{}\n{}",
                        row.title(),
                        row.branch_label(),
                        row.path,
                        row.badges(),
                        how
                    ))
                    .wrap(Wrap { trim: false })
                    .block(Block::bordered().title(" 片付けますか？ y 実行 / n・Esc 中止 "))
                    .yellow(),
                    dialog,
                );
            }
        } else {
            f.render_widget(Paragraph::new(" worktree はありません"), body);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const DATA: &str = r#"[{"id":"wt1","task":"テスト","repo":"/repo","path":"/repo/wt1","agent":null,"branch":"feature","base":"main","created_at":123,"last_activity_at":"2026-12-19","dirty_files":2,"ahead":null,"behind":null,"merged":null,"exists":false,"stale_days":5}]"#;
    const PORCELAIN: &str = "worktree /repo\nHEAD aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\nbranch refs/heads/main\n\nworktree /repo/wt1\nHEAD bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb\nbranch refs/heads/feature\n\nworktree /repo/wt2\nHEAD cccccccccccccccccccccccccccccccccccccccc\ndetached\nlocked reason\n";

    #[test]
    fn porcelain_parse() {
        let rows = parse_porcelain(PORCELAIN);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].branch.as_deref(), Some("main"));
        assert_eq!(rows[1].path, "/repo/wt1");
        assert_eq!(rows[1].branch.as_deref(), Some("feature"));
        assert!(rows[2].detached && rows[2].locked);
        assert_eq!(rows[2].branch_label(), "(detached ccccccc)");
    }

    #[test]
    fn awt_overlay_and_git_only_rows() {
        for json in [DATA.to_owned(), format!(r#"{{"worktrees":{DATA}}}"#)] {
            let metas = parse_awt(json.as_bytes()).unwrap();
            let mut git_rows = parse_porcelain(PORCELAIN);
            git_rows.remove(0);
            git_rows[0].dirty_files = Some(1); // git wins over awt's 2
            let rows = merge(git_rows, metas);
            assert_eq!(rows.len(), 2);
            assert_eq!(rows[0].title(), "テスト");
            assert_eq!(rows[0].badges(), "[実体消失][未コミット1][5日][awt]");
            // Git-only row stands on its own without awt.
            assert!(rows[1].awt.is_none());
            assert_eq!(rows[1].badges(), "[ロック]");
        }
        assert!(parse_awt(b"[{}]").is_err());
        // Awt row with no git counterpart is appended, not dropped.
        let rows = merge(vec![], parse_awt(DATA.as_bytes()).unwrap());
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].title(), "テスト");
    }

    #[test]
    fn confirm_locks_selection_and_can_cancel() {
        use KeyCode::*;
        let mut git_rows = parse_porcelain(PORCELAIN);
        git_rows.remove(0);
        let mut tab = super::Tab {
            rows: git_rows,
            ..Default::default()
        };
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
    fn temp_repo(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "agent-kanban-wt-test-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let repo = dir.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let repo_s = repo.to_string_lossy().into_owned();
        git(&repo_s, &["init", "-q", "-b", "main"]).unwrap();
        git(&repo_s, &["config", "user.email", "t@t"]).unwrap();
        git(&repo_s, &["config", "user.name", "t"]).unwrap();
        std::fs::write(repo.join("f"), "a\n").unwrap();
        git(&repo_s, &["add", "f"]).unwrap();
        git(&repo_s, &["commit", "-qm", "init"]).unwrap();
        dir
    }

    #[test]
    fn remove_refuses_stranded_detached_head() {
        let dir = temp_repo("detached");
        let repo = dir.join("repo").to_string_lossy().into_owned();
        let wt = dir.join("det").to_string_lossy().into_owned();
        git(&repo, &["worktree", "add", "-q", "--detach", &wt, "HEAD"]).unwrap();
        std::fs::write(dir.join("det/f"), "b\n").unwrap();
        git(&wt, &["commit", "-qam", "detached work"]).unwrap();
        let head = git(&wt, &["rev-parse", "HEAD"]).unwrap().trim().to_owned();
        let row = WtRow {
            path: wt.clone(),
            repo: repo.clone(),
            head: head.clone(),
            detached: true,
            ..Default::default()
        };
        // Clean but unreachable from any ref: refuse, keep the worktree.
        assert!(remove(&row).is_err());
        assert!(std::path::Path::new(&wt).exists());
        // Once a branch reaches the commit, removal is safe.
        git(&repo, &["branch", "rescued", &head]).unwrap();
        remove(&row).unwrap();
        assert!(!std::path::Path::new(&wt).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn remove_clears_vanished_worktree() {
        let dir = temp_repo("prunable");
        let repo = dir.join("repo").to_string_lossy().into_owned();
        let wt = dir.join("gone").to_string_lossy().into_owned();
        git(&repo, &["worktree", "add", "-q", &wt, "-b", "gone-branch"]).unwrap();
        std::fs::remove_dir_all(&wt).unwrap();
        let row = WtRow {
            path: wt,
            repo: repo.clone(),
            branch: Some("gone-branch".into()),
            prunable: true,
            ..Default::default()
        };
        remove(&row).unwrap();
        let list = git(&repo, &["worktree", "list", "--porcelain"]).unwrap();
        assert!(!list.contains("gone-branch"));
        let _ = std::fs::remove_dir_all(&dir);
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
