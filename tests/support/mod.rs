pub fn completed_run() -> serde_json::Value {
    serde_json::json!([{
        "databaseId":1,"workflowName":"check","status":"completed","conclusion":"success",
        "startedAt":"2025-01-01T00:00:00Z","updatedAt":"2025-01-01T00:00:07Z"
    }])
}
