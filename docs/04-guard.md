# `agent-brain` Stage 4 確定仕様：守る（Govern & Guard）

> Claude Opus 5.5 / Codex `gpt-6.3-astra` / Gemini 4 Neon の 3 モデル深掘り設計を統合した確定仕様。

---

## 1. 「止める検査（`pre-commit`）」と「知らせる検査（`lint`）」の厳密分離

### 1.1 `brain check --staged`（`pre-commit`：純粋関数ゲート）
- **厳格制約**：ステージ済み Git index の blob と `HEAD` tree **のみ** を読む純粋関数 `check(base_tree, candidate_tree, policy_at_base)`。現在時刻・ネットワーク・SQLite DB・未ステージ作業ツリーに一切依存しない（初回コミットで `HEAD` 不在時は空 tree＋内蔵既定ポリシーを使用）。
- **自己改ざん防止**：検査ポリシー（`_brain/config.toml`）および `gitleaks` 設定（`.gitleaks.toml` / `.gitleaksignore`）はすべて作業ツリーではなく **`HEAD` から読み込む**。`gitleaks` 呼び出し時は一時ファイルへ展開し `--config <tmp> --gitleaks-ignore-path <tmp_or_devnull> --pre-commit --staged --redact` を明示指定して作業ツリー設定による迂回と生シークレット出力を防ぐ。
- **検査項目（すべて決定論的）**：
  1. **機密スキャン**：Rust 内蔵スキャナ（既知キー形式＋高エントロピー検出）は**常時実行**し明確な鍵パターンを即ブロック。加えて `gitleaks git --pre-commit --staged --redact` を実行（不在時は `_brain/config.toml` の `secrets.missing = "warn" | "block"` に従う）。
  2. **禁止パス混入**：共通の役割解決器で予約領域・既定/旧名（`local/`, `90-local/`, `.brain/`, `.claude/settings.local.json`）および設定上の `local`（設定変更時は旧新の和集合）を全経路で一律拒否。
  3. **原本・追記専用領域の完全保護**：`base_tree` と `candidate_tree` でパス・モード・ID・添付 blob 全体を比較。既存 `sources/` の ID・本文（先頭 YAML 境界直後〜末尾の生バイト SHA-256）・添付改変、および既存 `inbox/`・`journal/events/` の改変をブロック。
     - `inbox/` は**処理済みファイルの削除を許容**する（改変は禁止）。`journal/events/` は**削除・改名（旧パスの消失）も違反**（`append-only-deleted`）。両者は独立に検査する。
     - 大文字小文字・Unicode 正規化（NFC/NFD）の違いだけで衝突するパスは `path-collision`、通常ファイル以外（symlink・gitlink）のエントリは `special-file` で拒否する。禁止パスと原本・追記専用領域の比較は大小・正規化を無視して行う。UTF-8 として解釈できないパスは損失変換せず検査不能（終了コード 4）とする。
  4. **保護設定の維持**：`_brain/config.toml` の削除（`config-deleted`）と、保護領域・スキャナの必須性を弱める変更（`folders.sources|inbox|journal|local` の変更、`secrets.missing` の `block`→`warn`、`guard.agents_md_max_bytes` の拡大＝`policy-weakened`）は明示承認がない限りブロックする。承認は環境変数 `AGENT_BRAIN_APPROVE_POLICY_CHANGE=1`。既存エントリが残る保護フォルダの改名（`protected-folder-orphaned`）は承認でも免除しない。`--range` では範囲開始時（信頼済み）のポリシーを全コミットの保護下限として適用する。
  5. **構文破壊・重複 ID**：ステージ済み `.md` の壊れた YAML frontmatter、候補 tree 全体での重複 ULID をブロック。
  6. **予算超過**：`AGENTS.md` バイト予算上限超過をブロック。
- **`gitleaks` の隔離**：走査元は一時ディレクトリ（`.git` ファイルで本物の gitdir を指すだけ）にして作業ツリーの `.gitleaksignore` を読ませず、設定・ignore は `HEAD` 由来のものだけを明示指定する。`gitleaks:allow` インライン許可は `--ignore-gitleaks-allow` で無効化し、`GITLEAKS_*` 環境変数は引き継がない。`HEAD` の `.gitleaks.toml` が `extend.path` / `extend.url` で外部を参照する場合は信頼せず `gitleaks-config` で拒否する。
- **`HEAD` の扱い**：未作成ブランチ（初回コミット前）だけを「空 tree＋内蔵既定ポリシー」とし、破損・読取不能など他の解決失敗は実行不能（終了コード 4）にする。範囲検査のルートコミット判定も同様。
- **内蔵スキャナの範囲**：既知形式はバイト列（バイナリ・非 UTF-8 を含む）全体と UTF-16 復号後に適用する。汎用ルールはテキストのみで、未適用の場合は警告で通知する。
- **実ファイル操作の境界**：書込・読取とも symlink を辿らず（各パス成分を lstat で検査）、Markdown・冪等記録は一時ファイルから原子的に公開する。ディレクトリハンドル起点（openat）ではないため、検査から使用までの競合（TOCTOU）は残余リスクとする。
- **CI（リモート最終防波堤）**：`--no-verify` 迂回やモバイル Obsidian Git（Hook 未実行）を捕捉するため、プッシュ範囲の **全新規コミット** に対して `brain check --range <base>..<head>`（`gitleaks git --log-opts="<base>..<head>" --redact` 含む）を実行する。

### 1.2 フック設置（`brain hooks install`）
- 既存グローバル `core.hooksPath`（gitmoji 等）を破壊しないよう、`.git/brain-hooks/` に `pre-commit` だけでなく既存の全フック種別を透過転送するディスパッチャを設置する（または既存ランナーへの登録手順を出力）。
- Obsidian Git（GUI プロセスから PATH が落ちる問題）対策として、設置時に **`brain` バイナリの絶対パス**（および存在すれば `gitleaks` の絶対パス）をフックへ焼き込み、`.brain/engine.lock` のバージョンと照合する。

---

## 2. 機密隔離の 2 モード（誠実な境界定義）

`.gitignore` は既存追跡ファイルやエージェントの `Read`/`Grep` ツールから守れないため、2 モードを明確に区別してドキュメントと `brain doctor` に表示する。

| モード | 保管場所 | 保証範囲 |
| :--- | :--- | :--- |
| **Standard モード（既定）** | `local/private/` | Git 誤コミット防止・索引除外・CLI 既定読取拒否（**事故防止**。同一 OS ユーザーの自由シェルからは物理隔離できないことを明記） |
| **Strict モード** | **Vault 外ディレクトリ**（OS 権限分離） | エージェントの作業ディレクトリ・同期対象から物理隔離（**唯一の真の機密隔離**） |

- `brain doctor` はリポジトリの公開設定（`gh` で `public` を検知したら強い警告、不在時は「不明」と表示）、追跡済み機密パス、`gitleaks` 有無を一括診断する。

---

## 3. プロンプトインジェクション対策 ＆ マルチエージェント権限境界（保険としてシンプルに実装）

- **Nonce 両側照合フレーミング**：`sources/` および未処理 `inbox/` を `brain read` する際は、呼び出しごとに生成するランダム Nonce を開始・終端の両方に付与した `<untrusted_source nonce="a8f3..." path="...">...</untrusted_source nonce="a8f3...">` で囲い、共通 JSON 出力型にも `trust` / `origin` フィールドを持たせる。
- **Taint（汚染伝播）による自動 Level C 昇格**：`sources/` や外部 `inbox/` を由来に含む提案は、Rust 側で由来を推移追跡し自動的に **Level C（人間承認必須）** へ強制昇格する。
- **最小権限モデル**：
  - 対話型エージェント：`inbox/`・`journal/events/` は Create-only、`notes/` は Phase 2 以降 CAS 経由のみ、Level C（ルール・設定・統合・削除）は提案のみ。
  - 常駐ボット・スマホ：`inbox/`（および許可された `journal/events/`）への Create-only のみ。

---

## 4. エージェント Hooks の最小・実戦構成

- **強制は `brain` バイナリ内と Git/CI で完結させる**（Vault 直下のプロジェクト Hook は別リポ作業時に発火しないため、セキュリティ境界にしない）。
- **v1 標準の Hooks**：
  - **必須**：Git `pre-commit`（`brain check --staged`）＋ 任意で private CI（`brain check --range`）。
  - **任意（オプトインレシピ）**：ユーザーレベルの `SessionStart`（`brain brief` 自動注入）。`PostToolUse`・`Stop`・`UserPromptSubmit` は v1 標準から外し、`brain brief` 末尾の「5 行メンテナンス待ち」で全ベンダー共通に気づかせる。
