//! コマンドライン定義（clap）。

use clap::{Args, Parser, Subcommand};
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
    /// inbox/ に未処理入力を新規作成する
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
    /// ノート操作（Phase 1 は新規作成のみ）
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

#[derive(Subcommand, Debug)]
pub enum HooksAction {
    /// 透過ディスパッチャを .git/brain-hooks/ に設置する
    Install,
}

#[derive(Subcommand, Debug)]
pub enum JournalAction {
    /// journal/events/ にイベントを新規作成する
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
    /// notes/<title>.md を新規作成する（既存なら終了コード 3）
    New {
        title: String,
        #[arg(long = "type", default_value = "note")]
        kind: String,
        /// カンマ区切りタグ
        #[arg(long, value_delimiter = ',')]
        tags: Vec<String>,
        #[arg(long)]
        by: Option<String>,
    },
}

impl Command {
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
            Command::Note { .. } => "note.new",
            Command::Lint { .. } => "lint",
            Command::Brief { .. } => "brief",
        }
    }
}
