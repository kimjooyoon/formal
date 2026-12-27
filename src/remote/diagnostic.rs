use serde_json::{Value, json};

use crate::Result;
use crate::fault::fault;

pub(crate) fn runs(raw: &str) -> Result<Vec<Value>> {
    let mut rows: Vec<Value> = serde_json::from_str(raw)?;
    for (index, row) in rows.iter_mut().enumerate() {
        if !row["databaseId"].is_u64()
            || !row["workflowName"].is_string()
            || !row["status"].is_string()
            || !row["conclusion"].is_string()
        {
            return Err(fault!("json", "said": "invalid workflow run", "index": index));
        }
        let seconds = super::clock::seconds(&row["startedAt"], &row["updatedAt"]);
        *row = json!({
            "id":row["databaseId"],"workflow":row["workflowName"],
            "status":row["status"],"conclusion":row["conclusion"],"seconds":seconds
        });
    }
    Ok(rows)
}

pub(crate) fn jobs(raw: &str) -> Option<Vec<Value>> {
    let view: Value = serde_json::from_str(raw).ok()?;
    let mut found = Vec::new();
    for job in view["jobs"].as_array()? {
        job.as_object()?;
        if !matches!(job["conclusion"].as_str(), Some("success" | "skipped")) {
            found.push(json!({
                "id":job["databaseId"],"name":job["name"],"conclusion":job["conclusion"],"url":job["url"]
            }));
        }
    }
    Some(found)
}

pub(crate) fn annotations(raw: &str) -> Option<Vec<Value>> {
    let notes: Vec<Value> = serde_json::from_str(raw).ok()?;
    notes
        .iter()
        .take(3)
        .map(|note| {
            let message = note["message"].as_str()?;
            Some(Value::String(message.chars().take(300).collect()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_keep_order_and_zero_missing_or_unreadable_times() {
        let list = json!([
            {"databaseId":9007199254740993_u64,"workflowName":"build","status":"completed","conclusion":"success",
             "startedAt":"2024-02-29T23:59:58Z","updatedAt":"2024-03-01T00:00:03Z","extra":1},
            {"databaseId":2,"workflowName":"lint","status":"in_progress","conclusion":"","startedAt":"bad"},
            {"databaseId":1,"workflowName":"test","status":"queued","conclusion":""}
        ]);
        let expected = json!([
            {"id":9007199254740993_u64,"workflow":"build","status":"completed","conclusion":"success","seconds":5},
            {"id":2,"workflow":"lint","status":"in_progress","conclusion":"","seconds":0},
            {"id":1,"workflow":"test","status":"queued","conclusion":"","seconds":0}
        ]);
        assert_eq!(Value::Array(runs(&list.to_string()).unwrap()), expected);
        assert!(runs("[]").unwrap().is_empty());
        for (field, value) in [
            ("databaseId", json!("1")),
            ("workflowName", Value::Null),
            ("status", json!(false)),
            ("conclusion", json!([])),
        ] {
            let mut invalid = list.clone();
            invalid[1][field] = value;
            assert!(runs(&invalid.to_string()).is_err());
        }
    }

    #[test]
    fn jobs_filter_only_success_and_skipped_without_truncating_failures() {
        let view = json!({"jobs":[
            {"databaseId":1,"conclusion":"success"},
            {"databaseId":2,"name":"test","conclusion":"failure","url":"u","steps":[1]},
            {"databaseId":3,"conclusion":"skipped"},
            {"databaseId":4,"name":"lint","conclusion":"cancelled","url":"v"},
            {"databaseId":5,"name":"build","conclusion":"timed_out","url":"w"},
            {"databaseId":6,"name":"wait","conclusion":null}
        ]});
        let expected = json!([
            {"id":2,"name":"test","conclusion":"failure","url":"u"},
            {"id":4,"name":"lint","conclusion":"cancelled","url":"v"},
            {"id":5,"name":"build","conclusion":"timed_out","url":"w"},
            {"id":6,"name":"wait","conclusion":null,"url":null}
        ]);
        assert_eq!(Value::Array(jobs(&view.to_string()).unwrap()), expected);
        assert_eq!(jobs(&json!({"jobs":[]}).to_string()), Some(vec![]));
    }

    #[test]
    fn annotation_limits_count_unicode_scalars_and_apply_in_source_order() {
        let wide = "界".repeat(299) + "🚀";
        let base = "x".repeat(299) + "e";
        let notes = json!([
            {"message":format!("{wide}extra")},{"message":format!("{base}\u{301}")},
            {"message":"\n\"line\""},{"message":"fourth"}
        ]);
        assert_eq!(annotations(&notes.to_string()).unwrap(), vec![json!(wide), json!(base), json!("\n\"line\"")]);
        assert_eq!(annotations("[]"), Some(vec![]));
    }

    #[test]
    fn damaged_payloads_never_report_a_partial_list() {
        for raw in ["{", "{}", "[] []", "null", "[false]"] {
            assert!(runs(raw).is_err());
            assert!(jobs(raw).is_none());
            assert!(annotations(raw).is_none());
        }
        assert!(jobs(&json!({"jobs":[{"conclusion":"failure"},false]}).to_string()).is_none());
        assert!(annotations(&json!([{"message":"first"},{"message":1}]).to_string()).is_none());
    }
}
