use serde_json::json;

#[test]
fn github_queries_keep_projection_in_rust() {
    for (file, source) in [
        ("remote.rs", include_str!("../remote.rs")),
        ("ship.rs", include_str!("../ship.rs")),
        ("pin.rs", include_str!("../pin.rs")),
    ] {
        assert!(!source.contains("--jq") && !source.contains("\"-q\", \"."), "{file}");
    }
}

#[derive(serde::Serialize)]
struct Job {
    id: u64,
    name: &'static str,
    status: &'static str,
    conclusion: Option<&'static str>,
    started_at: Option<&'static str>,
    completed_at: Option<&'static str>,
}

#[test]
fn mixed_jobs_reach_the_workflow_decision_in_order() {
    let job = |id, name, conclusion: Option<&'static str>, completed_at| Job {
        id,
        name,
        conclusion,
        completed_at,
        status: if conclusion.is_some() { "completed" } else { "pending" },
        started_at: conclusion.map(|_| "2024-02-29T23:59:58Z"),
    };
    let jobs = [
        job(9_007_199_254_740_993, "build", Some("success"), Some("2024-03-01T00:00:03Z")),
        job(2, "publish", None, None),
        job(3, "matrix-a", Some("failure"), Some("2024-03-01T00:00:05Z")),
        job(4, "matrix-b", Some("cancelled"), Some("2024-03-01T00:00:06Z")),
    ];
    let raw = json!({"total_count":jobs.len(),"jobs":jobs}).to_string();
    let rows = super::feed::jobs(&raw).unwrap();
    assert_eq!(rows.len(), jobs.len());
    for ((row, job), (elapsed, good)) in rows.iter().zip(jobs).zip([(5, true), (0, false), (7, false), (8, false)]) {
        assert_eq!(*row, json!({"id":job.id,"name":job.name,"conclusion":job.conclusion,"seconds":elapsed}));
        assert_eq!(super::is_good(&row["conclusion"]), good);
    }
}

#[test]
fn corrupt_annotations_cannot_confirm_a_job() {
    let raw = json!([{"title":"tested","message":"abc checks 5a peer:123"}]).to_string();
    let said = super::notes::tested(&raw).unwrap();
    assert_eq!(super::tested(&said, "abc").unwrap()["with"], json!({"peer":"123"}));
    for invalid in [format!("{raw}null"), json!({"status":403,"message":said}).to_string()] {
        assert!(super::notes::tested(&invalid).is_err());
    }
}
