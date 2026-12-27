use super::{select::Pick, summarize};
use serde_json::{Value, json};

const TEST: &str = "orders::crowd_orders_8";
const OTHER: &str = "orders::crowd_orders_80";
const KEY: &str = "orders.w8.owner.net_payout";
const ONE: &str = "test result: ok. 1 passed; 0 failed";
const TWO: &str = "test result: ok. 2 passed; 0 failed";

fn pick() -> Pick<'static> {
    Pick { repo: "observer", test: TEST, key: KEY }
}

fn compare(out: &str, exact: &[&str]) -> (Value, Value) {
    let plain = summarize(out, exact, None).unwrap();
    let mut selected = summarize(out, exact, Some(pick())).unwrap();
    assert!(plain.get("answer_u64").is_none());
    let added = selected.to_string().len().checked_sub(plain.to_string().len()).unwrap();
    assert!((1..=384).contains(&added), "added {added} bytes");
    let field = selected.as_object_mut().unwrap().remove("answer_u64").unwrap();
    assert_eq!(selected, plain);
    assert_eq!(field["test"], TEST);
    assert_eq!(field["key"], KEY);
    (plain, field)
}

fn one(decimal: &str) -> Value {
    let out = format!("test {TEST} ... under mode=alone workers=8\nanswered {KEY} = {decimal}\nok\n{ONE}\n");
    let (plain, field) = compare(&out, &[TEST]);
    assert_eq!(plain, json!({"passed":1,"exact":[TEST],"answers":1,"measured":[]}));
    field
}

fn unavailable(field: &Value, status: &str) {
    assert_eq!(field["status"], status);
    assert!(field.get("decimal").is_none() && field.get("under").is_none());
}

#[test]
fn one_canonical_unsigned_decimal_including_zero_and_the_full_width_is_exact() {
    for value in [0, 1, 9_007_199_254_740_993, u64::MAX] {
        let decimal = value.to_string();
        let field = one(&decimal);
        assert_eq!(field["status"], "ok");
        assert_eq!(field["decimal"], decimal);
        assert_eq!(field["under"], json!({"mode":"alone","workers":"8"}));
    }
}

#[test]
fn invalid_or_noncanonical_values_are_never_coerced() {
    for text in [
        "18446744073709551616",
        "",
        " 1",
        "1 ",
        "0x10",
        "null",
        "-1",
        "-0",
        "+1",
        "00",
        "012",
        "1.0",
        "1e2",
        "7768/8739",
        "1 = 2",
        "private-payload",
    ] {
        let field = one(text);
        unavailable(&field, "not_u64");
        assert!(!field.to_string().contains("private-payload"));
    }
}

#[test]
fn any_second_answer_is_ambiguous_even_if_identical_or_only_one_parses() {
    for (left, right) in [("7", "7"), ("7768", "8739"), ("null", "7"), ("7", "+7"), ("01", "-1")] {
        let out = format!(
            "test {TEST} ... answered {KEY} = {left}\nunder mode=shared\nanswered {KEY} = {right}\nok\n{ONE}\n"
        );
        let (plain, field) = compare(&out, &[TEST]);
        assert_eq!(plain["answers"], 2);
        unavailable(&field, "ambiguous");
    }
}

#[test]
fn a_nearby_test_or_key_cannot_supply_a_missing_answer() {
    let out = format!(
        "test {TEST} ... answered {KEY}.extra = 7768\nanswered unrelated = answered {KEY} = 7768\nok\n\
         test {OTHER} ... answered {KEY} = 8739\nok\n{TWO}\n"
    );
    let (plain, field) = compare(&out, &[TEST, OTHER]);
    assert_eq!(plain["answers"], 3);
    unavailable(&field, "missing");
    for hidden in ["7768", "8739"] {
        assert!(!field.to_string().contains(hidden) && !plain.to_string().contains(hidden));
    }
    let no_answers = format!("test {TEST} ... ok\n{ONE}\n");
    let (plain, field) = compare(&no_answers, &[TEST]);
    assert_eq!(plain["answers"], 0);
    unavailable(&field, "missing");
}

#[test]
fn equal_answer_counts_preserve_distinct_selected_values_and_their_conditions() {
    let mut defaults = Vec::new();
    for (wanted, hidden) in [("7768", "8739"), ("8739", "7768")] {
        let out = format!(
            "test {OTHER} ... under mode=alone prior=other\nanswered {KEY} = {hidden}\nok\n\
             test {TEST} ... under mode=shared processes=1 sessions=8 at_once=8 span=orders\n\
             measured latency 12 ms\nanswered {KEY} = {wanted}\nunder mode=alone later=other\n\
             answered unrelated = private-answer\nmeasured finish 4 ms\nok\n{TWO}\n"
        );
        let (plain, field) = compare(&out, &[OTHER, TEST]);
        let context = json!({"mode":"shared","processes":"1","sessions":"8","at_once":"8","span":"orders"});
        assert_eq!(plain["answers"], 3);
        assert_eq!(
            plain["measured"],
            json!([["latency",12.0,"ms",context],["finish",4.0,"ms",{"mode":"alone","later":"other"}]])
        );
        assert_eq!(field["status"], "ok");
        assert_eq!(field["decimal"], wanted);
        assert_eq!(field["under"], context);
        for report in [&plain, &field] {
            let text = report.to_string();
            assert!(!text.contains(hidden) && !text.contains("private-answer"));
        }
        defaults.push(plain);
    }
    assert_eq!(defaults[0], defaults[1]);
}

#[test]
fn immediate_answer_resets_prior_test_conditions() {
    let out = format!(
        "test {OTHER} ... under mode=shared processes=17\nanswered {KEY} = 8739\nok\n\
         test {TEST} ... answered {KEY} = 7768\nunder mode=alone\nok\n{TWO}\n"
    );
    let (_, field) = compare(&out, &[OTHER, TEST]);
    assert_eq!(field["status"], "ok");
    assert_eq!(field["decimal"], "7768");
    assert_eq!(field["under"], json!({}));
}

#[test]
fn answers_emitted_outside_the_selected_test_are_not_attributed_to_it() {
    for end in ["ok", "ok <0.01s>", "test elsewhere ... ignored, a measurement"] {
        let out = format!(
            "answered {KEY} = 1212\ntest {TEST} ... under mode=alone\n{end}\n\
             answered {KEY} = 3434\n{ONE}\nanswered {KEY} = 5656\n"
        );
        let (plain, field) = compare(&out, &[TEST]);
        assert_eq!(plain["answers"], 3);
        unavailable(&field, "missing");
        for value in ["1212", "3434", "5656"] {
            assert!(!field.to_string().contains(value) && !plain.to_string().contains(value));
        }
    }
}

#[test]
fn selected_answers_refuse_stale_duplicate_or_unbounded_conditions() {
    let many = (0..33).map(|i| format!("a{i}=b")).collect::<Vec<_>>().join(" ");
    for fields in [
        "",
        "broken",
        "=42",
        "mode=",
        "mode=a mode=b",
        "mode=alone mode=alone",
        &many,
        &format!("x={}", "0".repeat(1023)),
    ] {
        let out = format!("test {TEST} ... under mode=alone\nunder {fields}\nanswered {KEY} = 1\nok\n{ONE}\n");
        assert!(summarize(&out, &[TEST], None).is_ok());
        assert!(summarize(&out, &[TEST], Some(pick())).unwrap_err().is("answer_conditions"));
    }
    let out = format!("test {TEST} ... under broken\nunder mode=cold\nanswered {KEY} = 0\nok\n{ONE}\n");
    assert_eq!(compare(&out, &[TEST]).1["under"], json!({"mode":"cold"}));
}

#[test]
fn selection_cannot_override_existing_verification_failures() {
    for out in [
        format!("test {OTHER} ... answered {KEY} = 9\nok\n{ONE}"),
        format!("test {TEST} ... answered {KEY} = 9\nok\ntest result: ok. 0 passed; 0 failed"),
        format!("test {TEST} ... answered {KEY} = 9\nmeasured time NaN ms\nok\n{ONE}"),
    ] {
        assert!(summarize(&out, &[TEST], None).is_err());
        assert!(summarize(&out, &[TEST], Some(pick())).is_err());
    }
}
