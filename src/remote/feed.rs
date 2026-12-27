use serde_json::{Value, json};

use crate::Result;
use crate::fault::fault;

fn project(raw: &str, key: &str, row: impl Fn(&Value) -> Value) -> Result<Vec<Value>> {
    let response: Value = serde_json::from_str(raw)?;
    let items = response.get(key).and_then(Value::as_array).ok_or_else(|| fault!("missing_collection", "key": key))?;
    let mut rows = Vec::with_capacity(items.len());
    for (i, item) in items.iter().enumerate() {
        if !item.is_object() {
            return Err(fault!("invalid_row", "key": key, "index": i));
        }
        rows.push(row(item));
    }
    Ok(rows)
}

pub(crate) fn runs(raw: &str) -> Result<Vec<Value>> {
    project(raw, "workflow_runs", |r| {
        json!({
            "id":r["id"], "run_attempt":r["run_attempt"], "path":r["path"], "status":r["status"],
            "conclusion":r["conclusion"], "html_url":r["html_url"], "head_sha":r["head_sha"],
            "head_branch":r["head_branch"]
        })
    })
}

pub(crate) fn jobs(raw: &str) -> Result<Vec<Value>> {
    project(raw, "jobs", |j| {
        json!({
            "id":j["id"], "name":j["name"], "conclusion":j["conclusion"],
            "seconds":super::clock::seconds(&j["started_at"], &j["completed_at"])
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_keep_failures_pending_branches_and_attempts_in_order() {
        let failed = json!({"id":u64::MAX,"run_attempt":2,"path":"build.yml","status":"completed",
            "conclusion":"failure","html_url":"u","head_sha":"ab","head_branch":"work/x"});
        let pending = json!({"id":7,"run_attempt":1,"path":"build.yml","status":"queued",
            "conclusion":null,"html_url":"v","head_sha":"cd","head_branch":null});
        let mut response = json!({"workflow_runs":[failed,pending],"total_count":2});
        response["workflow_runs"][0]["actor"] = json!({"id":11});
        assert_eq!(runs(&response.to_string()).unwrap(), vec![failed, pending]);
    }

    #[test]
    fn jobs_use_timestamps_and_retain_unfinished_jobs() {
        let response = json!({"jobs":[
            {"id":1,"name":"check","conclusion":"failure","seconds":17,
             "started_at":"2025-01-01T00:00:58Z","completed_at":"2025-01-01T00:01:07Z"},
            {"id":2,"name":"build","conclusion":null,"started_at":"2025-01-01T00:02:00Z","completed_at":null},
            {"id":3,"name":"audit","conclusion":"skipped"}
        ]});
        assert_eq!(
            jobs(&response.to_string()).unwrap(),
            vec![
                json!({"id":1,"name":"check","conclusion":"failure","seconds":9}),
                json!({"id":2,"name":"build","conclusion":null,"seconds":0}),
                json!({"id":3,"name":"audit","conclusion":"skipped","seconds":0}),
            ]
        );
    }

    #[test]
    fn only_an_explicit_empty_collection_gives_no_rows() {
        let empty = json!({"workflow_runs":[],"jobs":[]}).to_string();
        assert!(runs(&empty).unwrap().is_empty());
        assert!(jobs(&empty).unwrap().is_empty());
        for bad in [
            json!({"message":"unavailable"}),
            json!([]),
            json!({"workflow_runs":null,"jobs":{}}),
            json!({"workflow_runs":[null],"jobs":[{"id":1},false]}),
        ] {
            let raw = bad.to_string();
            assert!(runs(&raw).is_err());
            assert!(jobs(&raw).is_err());
        }
        assert!(runs("{").is_err());
        assert!(jobs("{").is_err());
    }
}
