use crate::fault::fault;
use serde_json::Value;

pub(crate) fn tested(raw: &str) -> crate::Result<String> {
    let rows: Vec<Value> = serde_json::from_str(raw)?;
    let mut first = None;
    for (index, row) in rows.iter().enumerate() {
        let invalid = || fault!("invalid_annotation", "index": index);
        let message = row["message"].as_str().ok_or_else(invalid)?;
        match &row["title"] {
            Value::String(title) if title == "tested" && first.is_none() => first = Some(message),
            Value::String(_) | Value::Null => (),
            _ => return Err(invalid()),
        }
    }
    Ok(first.unwrap_or_default().to_owned())
}

pub(crate) fn published(raw: &str) -> crate::Result<bool> {
    let comparison: Value = serde_json::from_str(raw)?;
    let status = comparison["status"].as_str().ok_or_else(|| fault!("invalid_compare_status"))?;
    Ok(matches!(status, "ahead" | "identical"))
}

pub(crate) fn caches(raw: &str) -> Vec<u64> {
    let Ok(response) = serde_json::from_str::<Value>(raw) else {
        return Vec::new();
    };
    let Some(rows) = response["actions_caches"].as_array() else {
        return Vec::new();
    };
    rows.iter().filter_map(|row| row["id"].as_u64()).filter(|&id| id > 0).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn first_exact_annotation_preserves_message() {
        let rows = json!([
            {"title":null,"message":"notice"},
            {"title":"Tested","message":"other"},
            {"title":"tested","message":" c0 checks 5a lines:1b\n","path":"job"},
            {"title":"tested","message":"later"}
        ]);
        assert_eq!(tested(&rows.to_string()).unwrap(), " c0 checks 5a lines:1b\n");
        assert_eq!(tested(&json!([{"title":"other","message":"tested"}]).to_string()).unwrap(), "");
        assert_eq!(tested("[]").unwrap(), "");
        let empty = json!([{"title":"tested","message":""},{"title":"tested","message":"later"}]);
        assert_eq!(tested(&empty.to_string()).unwrap(), "");
    }

    #[test]
    fn invalid_annotations_cannot_supply_a_verdict() {
        for raw in [
            "[",
            "{}",
            "null",
            "[null]",
            r#"[["tested","text"]]"#,
            r#"[{"title":1,"message":"text"}]"#,
            r#"[{"title":"tested"}]"#,
            r#"[{"title":"tested","message":null},{"title":"tested","message":"later"}]"#,
            r#"[{"title":"tested","message":"first"},{}]"#,
        ] {
            assert!(tested(raw).is_err(), "{raw}");
        }
    }

    #[test]
    fn publication_needs_an_exact_compare_status() {
        for status in ["ahead", "identical"] {
            assert!(published(&json!({"status":status,"ahead_by":0}).to_string()).unwrap());
        }
        for status in ["behind", "diverged", "Ahead", "ahead ", "unknown", ""] {
            assert!(!published(&json!({"status":status}).to_string()).unwrap());
        }
        for raw in ["", "{}", r#""ahead""#, r#"{"status":true}"#, r#"[{"status":"ahead"}]"#] {
            assert!(published(raw).is_err(), "{raw}");
        }
    }

    #[test]
    fn cache_ids_are_positive_json_integers_in_response_order() {
        let response = json!({"actions_caches":[
            {"id":9},{"id":0},{"id":-1},{"id":1.0},{"id":"2"},{"id":true},{"id":null},
            {},null,{"id":u64::MAX},{"id":1}
        ]});
        assert_eq!(caches(&response.to_string()), [9, u64::MAX, 1]);
        for raw in ["{", "null", "{}", r#"[{"id":9}]"#, r#"{"actions_caches":{"id":9}}"#] {
            assert!(caches(raw).is_empty(), "{raw}");
        }
    }
}
