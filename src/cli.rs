//! コマンドライン定義（clap）。

use clap::{Args, Parser, Subcommand, ValueEnum};
use std::path::PathBuf;

#[derive(Parser, Debug)]
#[command(
    name = "brain",
    version,
    about = "Multi-agent Obsidian second brain engine"
)]
pub struct Cli {
    /// 構造化 JSON を stdout に出力する（schema_version: 1）
    #[arg(long, global = true)]
    pub json: bool,

    /// Vault のパス（未指定時は上位探索 → AGENT_BRAIN_VAULT）
    #[arg(long, global = true, value_name = "PATH")]
    pub vault: Option<PathBuf>,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Vault を初期化する（既存ファイルは上書きしない）
    Init {
        /// 初期化先（既定: カレントディレクトリ）
        #[arg(long)]
        path: Option<PathBuf>,
    },
    /// 環境・公開設定・機密境界を診断する
    Doctor,
    /// Git フックを管理する
    Hooks {
        #[command(subcommand)]
        action: HooksAction,
    },
    /// 決定論的ガード（pre-commit / CI）
    Check(CheckArgs),
    /// 00-inbox/ に未処理入力を新規作成する
    Capture {
        /// 本文（省略または `-` で stdin）
        text: Vec<String>,
        #[arg(long)]
        by: Option<String>,
        /// 冪等キー（同一キー同一入力は既存 ID を返す）
        #[arg(long)]
        key: Option<String>,
    },
    /// ハイブリッド日誌（イベント追加・統合表示）
    Journal {
        #[command(subcommand)]
        action: JournalAction,
    },
    /// ノート操作（新規作成・CAS 更新）
    Note {
        #[command(subcommand)]
        action: NoteAction,
    },
    /// Vault 全体の助言チェック（無変更）
    Lint {
        /// 助言がある場合に終了コード 1 を返す
        #[arg(long)]
        strict: bool,
    },
    /// 固定予算の起動文脈を出力する
    Brief {
        /// バイト予算（上限 4096）
        #[arg(long)]
        budget: Option<usize>,
    },
    /// SQLite 索引を増分更新する（--full で別 DB 構築→原子的置換）
    Reindex {
        #[arg(long)]
        full: bool,
    },
    /// 検索する（Tier 1、1,500 tok 予算。古い索引は検索前に自動更新）
    Find {
        /// クエリ（複数指定で RRF 統合）
        #[arg(required = true)]
        queries: Vec<String>,
        #[arg(long, value_enum, default_value_t = Scope::Notes)]
        scope: Scope,
        /// 有効時刻の基準日（YYYY-MM-DD）
        #[arg(long, value_name = "YYYY-MM-DD")]
        as_of: Option<String>,
        /// カード件数（最大 10）
        #[arg(long, default_value_t = 10)]
        limit: usize,
    },
    /// ノートを閲覧する（rev 付き、Tier 2、既定 3,000 tok）
    Read {
        /// ID・パス・タイトル
        target: String,
        #[arg(long)]
        section: Option<String>,
        #[arg(long)]
        budget: Option<usize>,
    },
    /// 誤記訂正（CAS、updated/verified_at 更新）
    Correct {
        target: String,
        #[arg(long, value_name = "SHA256")]
        expected_rev: String,
        /// 本文（省略または `-` で stdin）
        text: Vec<String>,
    },
    /// 世代交代：新ノート作成＋旧ノートを superseded で凍結
    Supersede {
        target: String,
        #[arg(long, value_name = "SHA256")]
        expected_rev: String,
        /// 新ノートのタイトル
        #[arg(long)]
        title: String,
        /// 新ノートの有効開始日（既定: 今日）
        #[arg(long, value_name = "YYYY-MM-DD")]
        effective: Option<String>,
        #[arg(long)]
        by: Option<String>,
        text: Vec<String>,
    },
    /// 撤回：status を retracted にする
    Retract {
        target: String,
        #[arg(long, value_name = "SHA256")]
        expected_rev: String,
        #[arg(long)]
        reason: String,
        /// `supersedes` が指す直前版の凍結を解除して active に戻す
        #[arg(long)]
        restore_previous: bool,
    },
    /// リネーム（CAS、旧タイトルを aliases へ追加）
    Mv {
        target: String,
        new_title: String,
        #[arg(long, value_name = "SHA256")]
        expected_rev: String,
    },
    /// 昇格と退役：inbox 整理・反復のスキル化・宣言的チェックへの卒業
    Reflect(ReflectArgs),
    /// Vault の .agents/skills/ を各エージェントへ接続する
    Connect {
        #[arg(value_enum)]
        target: crate::connect::Target,
    },
    /// 単発の安全な Git 同期（pull --rebase → check → commit → push、常駐しない）
    Sync {
        /// コミットまで行い push しない
        #[arg(long)]
        no_push: bool,
        /// コミットメッセージ（既定: `auto: vault sync YYYY-MM-DD HH:MM:SS`）
        #[arg(long, value_name = "MSG")]
        message: Option<String>,
    },
    /// golden.jsonl で検索品質を評価する（forbid-leak > 0 で終了コード 1）
    Eval {
        #[arg(long, value_name = "PATH")]
        file: Option<PathBuf>,
    },
}

#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    /// 30-notes/・00-inbox/・10-journal/（20-sources/ を除く）
    Notes,
    /// 20-sources/ を含む全体
    All,
}

#[derive(Args, Debug)]
#[group(required = true, multiple = false)]
pub struct CheckArgs {
    /// ステージ済み index を HEAD と比較する
    #[arg(long)]
    pub staged: bool,
    /// <base>..<head> の全新規コミットを検査する
    #[arg(long, value_name = "BASE..HEAD")]
    pub range: Option<String>,
}

#[derive(Args, Debug)]
#[group(skip)]
pub struct ReflectArgs {
    /// 固定予算の整理パケットを出力する
    #[arg(
        long,
        conflicts_with_all = ["apply", "approve_pending"],
        required_unless_present_any = ["apply", "approve_pending"]
    )]
    pub prepare: bool,
    /// ops JSON を検証して適用する（--file 省略時は stdin）
    #[arg(long, conflicts_with = "approve_pending")]
    pub apply: bool,
    /// `--apply` で承認待ちになり保存された op（.brain/pending-reflect.json）だけを承認・適用する
    #[arg(long)]
    pub approve_pending: bool,
    /// prepare の予算（tok 相当、既定 4000）
    #[arg(long, requires = "prepare")]
    pub budget: Option<usize>,
    /// ops JSON ファイル
    #[arg(long, value_name = "PATH", requires = "apply")]
    pub file: Option<PathBuf>,
    /// Level C（graduate_check）の適用を承認する
    #[arg(long, requires = "apply")]
    pub approve: bool,
    /// 書き手（--apply / --approve-pending 用）
    #[arg(long, conflicts_with = "prepare")]
    pub by: Option<String>,
}

#[derive(Subcommand, Debug)]
pub enum HooksAction {
    /// 透過ディスパッチャを .git/brain-hooks/ に設置する
    Install,
}

#[derive(Subcommand, Debug)]
pub enum JournalAction {
    /// 10-journal/events/ にイベントを新規作成する
    Add {
        text: Vec<String>,
        #[arg(long)]
        date: Option<String>,
        #[arg(long)]
        by: Option<String>,
        #[arg(long)]
        key: Option<String>,
    },
    /// 人間日誌と当日イベントを統合表示する
    Show { date: Option<String> },
}

#[derive(Subcommand, Debug)]
pub enum NoteAction {
    /// 30-notes/[<dir>/]<title>.md を新規作成する（既存なら終了コード 3）
    New {
        title: String,
        /// 作成先のサブフォルダ（例: `job-hunting/companies`。無ければ作成）
        #[arg(long, value_name = "DIR")]
        dir: Option<String>,
        /// note|project|decision（既定: note）
        #[arg(long = "type")]
        kind: Option<String>,
        /// カンマ区切りタグ
        #[arg(long, value_delimiter = ',')]
        tags: Vec<String>,
        #[arg(long)]
        by: Option<String>,
        /// 本文（`-` で stdin から読取。`- ` で始まる箇条書きもそのまま渡せる）。
        /// `---` で始まれば frontmatter 付きとして扱い、id・created・by を補う
        #[arg(long, allow_hyphen_values = true)]
        body: Option<String>,
    },
    /// CAS 楽観ロックで更新する（rev 不一致は 90-local/conflicts/ へ退避し終了コード 3）
    Update {
        target: String,
        #[arg(long, value_name = "SHA256")]
        expected_rev: String,
        /// 本文（省略または `-` で stdin。`---` で始まればファイル全体）
        text: Vec<String>,
    },
    /// 1 か所だけを置換する（frontmatter も対象。一致が 0 か所・複数なら無変更で終了コード 2）
    Edit {
        target: String,
        #[arg(long, value_name = "SHA256")]
        expected_rev: String,
        /// 置換前の文字列（ファイル内で 1 か所だけに一致すること）
        #[arg(long, allow_hyphen_values = true)]
        old: String,
        /// 置換後の文字列（空文字なら削除）
        #[arg(long, allow_hyphen_values = true)]
        new: String,
    },
}

impl Command {
    /// 成功後に索引の自動増分更新が必要な（Vault の Markdown を書き換える）コマンドか。
    pub fn writes_notes(&self) -> bool {
        matches!(
            self,
            Command::Capture { .. }
                | Command::Journal {
                    action: JournalAction::Add { .. }
                }
                | Command::Note { .. }
                | Command::Correct { .. }
                | Command::Supersede { .. }
                | Command::Retract { .. }
                | Command::Mv { .. }
        ) || matches!(self, Command::Reflect(a) if a.apply || a.approve_pending)
    }

    pub fn name(&self) -> &'static str {
        match self {
            Command::Init { .. } => "init",
            Command::Doctor => "doctor",
            Command::Hooks { .. } => "hooks.install",
            Command::Check(_) => "check",
            Command::Capture { .. } => "capture",
            Command::Journal {
                action: JournalAction::Add { .. },
            } => "journal.add",
            Command::Journal {
                action: JournalAction::Show { .. },
            } => "journal.show",
            Command::Note {
                action: NoteAction::New { .. },
            } => "note.new",
            Command::Note {
                action: NoteAction::Update { .. },
            } => "note.update",
            Command::Note {
                action: NoteAction::Edit { .. },
            } => "note.edit",
            Command::Lint { .. } => "lint",
            Command::Brief { .. } => "brief",
            Command::Reindex { .. } => "reindex",
            Command::Find { .. } => "find",
            Command::Read { .. } => "read",
            Command::Correct { .. } => "correct",
            Command::Supersede { .. } => "supersede",
            Command::Retract { .. } => "retract",
            Command::Mv { .. } => "mv",
            Command::Eval { .. } => "eval",
            Command::Reflect(a) if a.apply => "reflect.apply",
            Command::Reflect(a) if a.approve_pending => "reflect.approve_pending",
            Command::Reflect(_) => "reflect.prepare",
            Command::Connect { .. } => "connect",
            Command::Sync { .. } => "sync",
        }
    }
}
