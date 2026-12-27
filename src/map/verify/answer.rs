use super::select::Pick;
use crate::Result;
use crate::fault::fault;
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub(super) struct Answer<'a> {
    pick: Pick<'a>,
    active: bool,
    context_ok: bool,
    found: Found,
}

enum Found {
    Missing,
    NotU64,
    One { decimal: String, under: Value },
    Ambiguous,
}

fn canonical(value: &str) -> Option<String> {
    if value.len() > 20 {
        return None;
    }
    let decimal = value.parse::<u64>().ok()?.to_string();
    (value == decimal).then_some(decimal)
}

impl<'a> Answer<'a> {
    pub(super) fn new(pick: Pick<'a>) -> Self {
        Self { pick, active: false, context_ok: true, found: Found::Missing }
    }

    pub(super) fn visit(
        &mut self,
        test: Option<&str>,
        payload: &str,
        under: Option<&BTreeMap<&str, &str>>,
    ) -> Result<()> {
        if let Some(name) = test {
            self.active = name == self.pick.test;
            self.context_ok = true;
        }
        if !self.active || matches!(self.found, Found::Ambiguous) {
            return Ok(());
        }
        if let Some(fields) = payload.strip_prefix("under ") {
            self.context_ok = fields.len() <= 1024
                && under.is_some_and(|map| {
                    map.len() <= 32
                        && map.len() == fields.split(' ').count()
                        && fields.split(' ').all(|pair| {
                            pair.split_once('=')
                                .is_some_and(|(k, v)| !k.is_empty() && !v.is_empty() && map.get(k) == Some(&v))
                        })
                });
            return Ok(());
        }
        if matches!(payload, "ok" | "FAILED" | "ignored")
            || payload.starts_with("ignored, ")
            || payload.starts_with("ok <")
            || payload.starts_with("test result:")
            || (payload.starts_with("test ") && payload.contains(" ... "))
            || (payload.starts_with("running ") && (payload.ends_with(" tests") || payload.ends_with(" test")))
        {
            self.active = false;
            return Ok(());
        }
        let Some(value) = payload
            .strip_prefix("answered ")
            .and_then(|line| line.strip_prefix(self.pick.key))
            .and_then(|rest| rest.strip_prefix(" = "))
        else {
            return Ok(());
        };
        if !self.context_ok {
            return Err(fault!("answer_conditions", "test": self.pick.test));
        }
        self.found = if !matches!(self.found, Found::Missing) {
            Found::Ambiguous
        } else if let Some(decimal) = canonical(value) {
            Found::One { decimal, under: under.map_or_else(|| json!({}), |fields| json!(fields)) }
        } else {
            Found::NotU64
        };
        Ok(())
    }

    pub(super) fn finish(self) -> Value {
        let mut answer = json!({"test":self.pick.test,"key":self.pick.key});
        let status = match self.found {
            Found::Missing => "missing",
            Found::NotU64 => "not_u64",
            Found::Ambiguous => "ambiguous",
            Found::One { decimal, under } => {
                answer["decimal"] = Value::String(decimal);
                answer["under"] = under;
                "ok"
            }
        };
        answer["status"] = status.into();
        answer
    }
}
