use std::collections::BTreeMap;

use crate::Result;

// Of each file or program that a work reads, what stands in it.
pub type Versions = BTreeMap<String, String>;

pub fn changed(before: &Versions, after: &Versions) -> Vec<String> {
    let names = before.keys().chain(after.keys().filter(|name| !before.contains_key(*name)));
    names.filter(|name| before.get(*name) != after.get(*name)).cloned().collect()
}

pub fn conflict(paths: &[String]) -> String {
    format!("conflict {}", serde_json::json!({"changed":paths}))
}

// What a work finds is only true of what it read, so it is done again when that changed meanwhile.
pub fn steady<T>(
    tries: usize,
    versions: impl Fn() -> Result<Versions>,
    work: impl Fn() -> Result<T>,
) -> Result<(Versions, T)> {
    let (mut before, mut paths) = (versions()?, Vec::new());
    for _ in 0..tries {
        let done = work();
        let after = versions()?;
        paths = changed(&before, &after);
        if paths.is_empty() {
            return Ok((before, done?));
        }
        before = after;
    }
    Err(conflict(&paths).into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    #[test]
    fn only_what_was_read_unchanged_counts() {
        let files = RefCell::new(Versions::from([("a".into(), "1".into()), ("b".into(), "1".into())]));
        let works = Cell::new(0);
        let run = |edits: usize| {
            works.set(0);
            steady(
                3,
                || Ok(files.borrow().clone()),
                || {
                    works.set(works.get() + 1);
                    let seen = files.borrow()["b"].clone();
                    if works.get() <= edits {
                        files.borrow_mut().insert("b".into(), format!("{edits} {}", works.get()));
                    }
                    if seen == "bad" { Err("bad".into()) } else { Ok(seen) }
                },
            )
            .map(|(_, seen)| seen)
            .map_err(|e| e.to_string())
        };
        assert_eq!((run(0), works.get()), (Ok("1".into()), 1));
        assert_eq!((run(2), works.get()), (Ok("2 2".into()), 3));
        assert_eq!((run(3), works.get()), (Err(r#"conflict {"changed":["b"]}"#.into()), 3));
        files.borrow_mut().insert("b".into(), "bad".into());
        assert_eq!((run(1), works.get()), (Ok("1 1".into()), 2), "an error about what is gone");
        files.borrow_mut().insert("b".into(), "bad".into());
        assert_eq!(run(0), Err("bad".into()));
    }
}
