//! 出力契約：`--json` 時は `schema_version: 1` を含む JSON を stdout のみへ、診断は stderr へ。

use serde_json::{Value, json};

pub const SCHEMA_VERSION: u32 = 1;

/// サブコマンドの実行結果。
pub struct Output {
    /// コマンド名（JSON の `command`）。
    pub command: &'static str,
    /// 構造化データ（JSON オブジェクト）。`schema_version`/`command`/`ok` は自動付与。
    pub data: Value,
    /// 人間向け出力（stdout）。
    pub human: String,
    /// 終了コード（0 または 1）。
    pub code: u8,
    /// 警告（stderr）。
    pub warnings: Vec<String>,
}

impl Output {
    pub fn new(command: &'static str, data: Value, human: impl Into<String>) -> Self {
        Self {
            command,
            data,
            human: human.into(),
            code: 0,
            warnings: Vec::new(),
        }
    }

    pub fn with_code(mut self, code: u8) -> Self {
        self.code = code;
        self
    }

    pub fn with_warnings(mut self, warnings: Vec<String>) -> Self {
        self.warnings = warnings;
        self
    }

    /// `--json` 時に stdout へ出す 1 行（改行無し）。
    pub fn json_string(&self) -> String {
        let mut obj = serde_json::Map::new();
        obj.insert("schema_version".into(), json!(SCHEMA_VERSION));
        obj.insert("command".into(), json!(self.command));
        obj.insert("ok".into(), json!(self.code == 0));
        if !self.warnings.is_empty() {
            obj.insert("warnings".into(), json!(self.warnings));
        }
        if let Value::Object(map) = &self.data {
            for (k, v) in map {
                obj.insert(k.clone(), v.clone());
            }
        }
        Value::Object(obj).to_string()
    }

    pub fn emit(&self, as_json: bool) {
        for w in &self.warnings {
            eprintln!("warning: {w}");
        }
        if as_json {
            println!("{}", self.json_string());
        } else if !self.human.is_empty() {
            if self.human.ends_with('\n') {
                print!("{}", self.human);
            } else {
                println!("{}", self.human);
            }
        }
    }
}

pub fn emit_error(command: &str, err: &crate::error::AppError, as_json: bool) {
    emit_error_parts(
        command,
        err.kind.label(),
        err.kind.code(),
        &err.message,
        as_json,
    );
}

pub fn emit_error_parts(command: &str, kind: &str, code: u8, message: &str, as_json: bool) {
    eprintln!("error: {message}");
    if as_json {
        let v = json!({
            "schema_version": SCHEMA_VERSION,
            "command": command,
            "ok": false,
            "error": {
                "kind": kind,
                "code": code,
                "message": message,
            }
        });
        println!("{v}");
    }
}
