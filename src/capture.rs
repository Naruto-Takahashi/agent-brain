//! `brain capture`：`inbox/<ulid>.md` への Create-only 投入。

use crate::error::AppResult;
use crate::frontmatter::{FmValue, render};
use crate::idempotency::{self, Outcome};
use crate::output::Output;
use crate::vault::{Vault, now_iso, resolve_actor};
use serde_json::json;

pub fn run(vault: &Vault, text: &str, by: Option<&str>, key: Option<&str>) -> AppResult<Output> {
    let by = resolve_actor(by)?;
    let hash = idempotency::input_hash(&["capture", text]);
    let dir = vault.inbox_dir();
    let outcome = idempotency::with_key(vault, "capture", &by, key, &hash, || {
        let created = now_iso();
        let (id, path) = crate::vault::create_with_ulid(&dir, |id| {
            let fm = render(&[
                ("id", FmValue::Str(id.into())),
                ("type", FmValue::Str("capture".into())),
                ("created", FmValue::Str(created.clone())),
                ("by", FmValue::Str(by.clone())),
            ]);
            format!("{fm}\n{text}\n")
        })?;
        Ok((id, vault.rel(&path)))
    })?;
    let (rec, replayed) = match outcome {
        Outcome::Created(r) => (r, false),
        Outcome::Replayed(r) => (r, true),
    };
    let human = if replayed {
        format!("{} (既存・冪等再送)", rec.path)
    } else {
        rec.path.clone()
    };
    Ok(Output::new(
        "capture",
        json!({"id": rec.id, "path": rec.path, "replayed": replayed}),
        human,
    ))
}
