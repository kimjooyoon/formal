use crate::Result;
use crate::fault::fault;

const FLAG: &str = "--answer-u64";
const REPO_LIMIT: usize = 255;
const TEST_LIMIT: usize = 1024;
const KEY_LIMIT: usize = 128;

#[derive(Clone, Copy)]
pub(super) struct Pick<'a> {
    pub(super) repo: &'a str,
    pub(super) test: &'a str,
    pub(super) key: &'a str,
}

fn component(s: &str, limit: usize) -> bool {
    (1..=limit).contains(&s.len()) && s.trim() == s && !s.starts_with('-') && !s.chars().any(char::is_control)
}

fn repository(s: &str) -> bool {
    component(s, REPO_LIMIT) && !matches!(s, "." | "..") && !s.contains(['/', '\\', ':'])
}

pub(super) fn parse<'a>(extra: &'a [&'a str]) -> Result<(Option<Pick<'a>>, &'a [&'a str])> {
    let [FLAG, repo, test, key, siblings @ ..] = extra else {
        if extra.iter().any(|s| s.starts_with('-')) {
            return Err(fault!("bad_answer_u64", "field": "arguments"));
        }
        return Ok((None, extra));
    };
    if !repository(repo) {
        return Err(fault!("bad_answer_u64", "field": "repo"));
    }
    if !component(test, TEST_LIMIT) || matches!(*test, "." | "..") || test.contains(['/', '\\']) {
        return Err(fault!("bad_answer_u64", "field": "test"));
    }
    if !component(key, KEY_LIMIT) || !key.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
    {
        return Err(fault!("bad_answer_u64", "field": "key"));
    }
    if siblings.iter().any(|name| !repository(name)) {
        return Err(fault!("bad_answer_u64", "field": "sibling"));
    }
    Ok((Some(Pick { repo, test, key }), siblings))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordinary_arguments_are_returned_unchanged() {
        for names in [&[][..], &["wtn", "deals", "wtn"][..]] {
            let (pick, rest) = parse(names).unwrap();
            assert!(pick.is_none());
            assert!(std::ptr::eq(rest, names));
        }
    }

    #[test]
    fn only_a_leading_selector_is_consumed() {
        let argv = [FLAG, "wtn-zyme", "group::r#type::measure_\u{3b1}", "A.batch_2-u64", "formal", "deals"];
        let (pick, rest) = parse(&argv).unwrap();
        let pick = pick.unwrap();
        assert_eq!(&[pick.repo, pick.test, pick.key], &argv[1..4]);
        assert_eq!(rest, &argv[4..]);
        assert!(parse(&argv[..4]).unwrap().1.is_empty());
        for len in 1..4 {
            assert!(parse(&argv[..len]).is_err());
        }
        assert!(parse(&["formal", FLAG, "wtn", "measure", "count"]).is_err());
        assert!(parse(&[FLAG, "wtn", "measure", "count", FLAG, "wtn", "other", "n"]).is_err());
        assert!(parse(&["--answer-u64=wtn", "measure", "count"]).is_err());
    }

    #[test]
    fn malformed_components_are_refused() {
        for bad in ["", " ", ".", "..", "x/y", "../x", "/tmp", "x\\y", "-v", FLAG, "a\nb", "a\0b"] {
            assert!(parse(&[FLAG, bad, "t", "k"]).is_err());
            assert!(parse(&[FLAG, "x", bad, "k"]).is_err());
            assert!(parse(&[FLAG, "x", "t", "k", bad]).is_err());
        }
        for key in ["", "--help", "-n", "a/b", "a b", "a=b", "a::b", "\u{e9}", "n\n"] {
            assert!(parse(&[FLAG, "x", "t", key]).is_err());
        }
        let repo = "r".repeat(REPO_LIMIT);
        let test = "t".repeat(TEST_LIMIT);
        let key = "_".repeat(KEY_LIMIT);
        assert!(parse(&[FLAG, &repo, &test, &key]).is_ok());
        assert!(parse(&[FLAG, &(repo + "r"), "t", "k"]).is_err());
        assert!(parse(&[FLAG, "x", &(test + "t"), "k"]).is_err());
        assert!(parse(&[FLAG, "x", "t", &(key + "_")]).is_err());
    }
}
