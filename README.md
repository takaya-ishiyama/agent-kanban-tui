# agent-kanban-tui

Claude / Muse / Codex のセッションを5列で追う Linux・macOS 向けの端末アプリ。Rust、ratatui、crossterm を使い、単一の実行ファイルを生成します。GUI版 agent-kanban と同じ JSON と tmux サーバーを使います。

## 起動

Rust stable と日本語表示対応の端末を用意してください。140列×30行以上を推奨します。実セッションには tmux と選んだエージェントの CLI が必要です。git はブランチ取得、認証済みの gh は Issue / PR 情報取得用です。

```sh
export RUSTUP_HOME="$HOME/workspace/tools/rustup"
export CARGO_HOME="$HOME/workspace/tools/cargo"
export PATH="$CARGO_HOME/bin:$PATH"
cargo run
cargo run -- --seed
cargo build --release
```

初回はファイルがない場合だけサンプル7件を保存します。`--seed` は既存のサンプルだけを入れ替えます。サンプル操作でエージェントは起動しません。実行ファイルは `target/release/agent-kanban-tui` です。

## エージェントのコマンド指定

既定では PATH 上の `claude` / `muse` / `codex` を起動します。別の場所にある CLI を使いたい場合や、固定の引数を付けたい場合は、環境変数でエージェントごとに上書きできます。GUI版も同じ環境変数を使います。

```sh
export AGENT_KANBAN_CODEX_CMD="$HOME/workspace/tools/codex/bin/codex"
export AGENT_KANBAN_CLAUDE_CMD="claude"
export AGENT_KANBAN_MUSE_CMD="muse"
cargo run
```

- 未設定または空なら従来どおり PATH のコマンドを使います。新規起動と resume（`codex resume <id>` / `claude --resume <id>`）のどちらにも適用されます。
- パスに空白が含まれる場合は引用符で囲みます。固定の引数も続けられます。例: `AGENT_KANBAN_CODEX_CMD='"/opt/my tools/codex" -c model=x'`
- シェルは経由しません。引用符は単語の分割にだけ使われ、`~` や `$HOME` の展開、パイプ、リダイレクトは行われません（上の例のように、設定する時点でシェルに展開させてください）。指示文と resume の ID は、常に最後の1引数としてそのまま渡ります。
- 引用符が閉じていないなど、解釈できない指定は起動せずにエラーとして表示します。
- 環境変数はアプリの起動元の環境から読みます。GUI版をデスクトップから起動する場合は、その起動環境に設定されている必要があります。

## 操作

| 画面 | キー・操作 | 動作 |
| --- | --- | --- |
| ボード | h / l、← / →、Tab | 前後の列へ移動（カードのない列は飛ばす）。Tab は次列 |
| ボード | j / k、↓ / ↑ | 列内で選択 |
| ボード | Enter、n | 詳細、追加 |
| ボード | f | すべて → 要対応 → 実行中 → レビュー可 |
| ボード | / | タイトル・パス・ブランチ・指示文・エージェント・番号を検索 |
| 検索 | Enter、Esc | 確定、検索解除 |
| ボード | Esc、r | 検索とフィルタ解除、JSON再読込 |
| ボード | ?、q | ヘルプ、終了 |
| ボード | ホバー、クリック、ホイール | 強調、選択、対象列のスクロール |
| ボード | 別の列にドラッグ | 状態変更。実行中列への移動で起動・再開 |
| 詳細 | 1 / 2 / 3 / 4 / 5 | 未着手 / 実行中 / 要対応 / レビュー可 / 完了 |
| 詳細 | e | 未着手を編集 |
| 編集 | Enter、Esc | 保存、取消 |
| 詳細 | i | 起動済みのカードに追加指示を入力 |
| 追加指示 | Enter、Esc | 1行を送信、取消 |
| 詳細 | p、a | 一時停止・再開、アーカイブ |
| 詳細 | Esc、Enter、q | ボードへ戻る |
| 追加・編集 | Tab / Shift+Tab、↓ / ↑ | 項目移動 |
| 追加・編集 | ← / →、Space | エージェント切替 |
| 追加 | Enter、Esc | 次の項目へ進み最後に登録、取消 |
| 全画面 | Ctrl+C | 終了 |

列移動キーとホイールはカードのない列にフォーカスしません。空の列へカードを移す場合は、詳細の 1〜5 かドラッグを使ってください。

追加時はタイトル、既存ディレクトリのパス、指示文、エージェントを指定します。登録後は未着手です。詳細で 2 を押すと実際に CLI に指示が渡ります。詳細の接続コマンドを別端末で実行すると返答できます。tmux から離れるには Ctrl+B に続けて d を押します。

未着手ではタイトル、プロジェクトパス、指示文、エージェントを変更できます。タイトルと指示文は必須で、指示文の先頭に `-` は使えません。保存時に実在するディレクトリの正規パスと作業先のブランチを取得します。プロジェクトを変更すると元の worktree はディスクに残し、カードからは関連付けを外します。一度起動したカードは未着手へ戻せず、編集もできません（編集した指示文が生きているセッションに渡らないため）。指示の変更は追加指示（詳細で i）で送ってください。

実行中・要対応のカードは、監視開始または追加指示から30秒以上経過し、出力が10秒以上変わらず、末尾15行に入力プロンプトがあると自動でレビュー可になります。Codex は `Ask Codex to do anything`、Claude Code は行頭の `❯` または `? for shortcuts`、Muse はそのいずれかを検知します。質問・エラーは要対応を優先し、`Working (` や `esc to interrupt` の表示中はレビュー可にしません。アプリ再起動時は監視時間を数え直します。完了への移動は手動です。

追加指示は空白だけでは送信できません。tmux に文字列と Enter を順に送り、要対応・レビュー可なら実行中に戻します。セッションが見つからない場合はエラーを表示し、入力を残します。

約1秒ごとに実行中・要対応セッションの tmux 出力を取得します。最終行や入力欄の直前の質問やエラー表記から推定するため、誤判定はあり得ます。一時停止は実行中列に表示されます。完了やアーカイブはプロセスを終了しません。GUI版と同様、一時停止から別状態に移すとプロセスを再開します。

## PC 再起動後の会話の復元

自動復元は行いません。tmux セッションが消えると、実行中・要対応のカードは監視時に「要対応（エラー停止）」になります。カードの詳細で **2** を押して実行中に移してください。レビュー可のカードも同じ操作で再開できます。会話 ID（`agent_session_id`）が保存されていれば元の指示文を再送せずに再開し、ID がなければ指示文で新規起動します。

- Claude は初回に `claude --session-id <uuid>` で ID を指定し、復元時は `claude --resume <id>` を使います。
- Codex は起動直前と起動後の `~/.codex/sessions` を比較し、起動ディレクトリが一致する新しい `rollout-*.jsonl` から ID を取得します。復元時は `codex resume <id>` を使います。比較用の一覧はメモリ内だけに保持するため、起動直後はカンバンを動かしておいてください。検出前に終了・再読込した場合や、10分以内に検出できなかった場合は、次回の起動時に新しい会話になります。
- Muse は復元対象外です。tmux セッションが消えた場合は指示文で新規起動します。

未着手のカードでエージェントまたはプロジェクトパスを変更すると、保存した会話 ID はクリアされます。

## 共有データ

- Linux は `${XDG_DATA_HOME:-$HOME/.local/share}/dev.agent-kanban.desktop/sessions.json`
- macOS は `~/Library/Application Support/dev.agent-kanban.desktop/sessions.json`
- tmux は `-L agent-kanban` を使用。セッション名は JSON の id です。
- JSON はアーカイブ済みを含む配列です。ログはメモリ内に限定します。

GUI版とTUI版を同時起動しても、保存時にディスクの現状とカード単位でマージされるため、片方の追加・変更・削除がもう片方の保存で消えることはありません（同じカードを両方で変更した場合は更新時刻の新しい方が残ります）。ただし相手の変更が画面に出るのは次回の保存時か再起動時です。外部で変更された JSON は r で読み直せます。

## 開発

```sh
rustup component add rustfmt clippy
cargo test --manifest-path core/Cargo.toml
cargo test
cargo clippy --manifest-path core/Cargo.toml --all-targets -- -D warnings
cargo clippy --all-targets -- -D warnings
cargo fmt --all -- --check
```

`core/` にモデル、ストア、ボードの選択処理、tmux・git・gh 連携があります。ルートのテストには TestBackend による描画確認を含みます。GitHub Actions では Ubuntu と macOS で検査します。

## GUI版との比較メモ

| 比較項目 | GUI | TUI | 実測・所感 |
| --- | --- | --- | --- |
| 要対応を見つけるまで | 状態フィルタ | f、/ | 未計測 |
| セッション追加 | フォーム、worktree 作成 | キー入力、既存ディレクトリ | 未計測 |
| 返信まで | ターミナル起動 | 接続コマンド表示 | 未計測 |
| Issue / PR | 詳細取得・ブラウザ表示 | 既存番号表示、gh 取得関数あり | 未計測 |

## worktree タブ

ボードで `w` を押すと worktree タブを開きます。一覧の基本情報源は標準 git で、カードのプロジェクトパス（とカレントディレクトリ）を種に `git worktree list --porcelain` を読み、未コミット数・ahead/behind・最終コミットも git から取得します。awt は任意で、使える場合だけ `awt list --all --json` のメタデータ（タスク名・作成者・放置日数・マージ済み等）をパスで突き合わせて上乗せ表示します。awt が無くても一覧・詳細・片付けは成立します。環境変数 `AGENT_KANBAN_AWT_CMD` で awt の実行パスと固定引数を指定できます（例 `export AGENT_KANBAN_AWT_CMD='"/opt/my tools/awt"'`）。

- 片付け（`d` → `y`）は、awt 管理下なら `awt release`（安全チェック付き）、それ以外は `git worktree remove` を使います。未コミットの変更がある場合は理由を表示して中止し、`--force` は自動で付けません。メインの作業ツリーは一覧に出ません。

- `j/k`・上下キーで選択、`Enter` または `o` でパスを含む詳細、`Esc` で一覧に戻ります。
- `d` の後に `y` で片付けを実行します。強制削除は行いません。`n` または `Esc` で中止できます。
- `r` で再読込、一覧の `Esc` または `q` でボードに戻ります。
