use std::fs;
use std::path::Path;

use crate::{Result, digest, ship, tracked, write};

const KEPT: &str = "target/map.surface";
const PLAIN: [&str; 14] = [
    "allow",
    "cfg",
    "cold",
    "deprecated",
    "doc",
    "expect",
    "ignore",
    "inline",
    "must_use",
    "non_exhaustive",
    "test",
    "track_caller",
    "warn",
    "deny",
];

// Stands for all that the index of a repository can depend on in the code of one that it uses.
pub(super) fn of(folder: &Path, code: &str) -> Result<String> {
    let kept = folder.join(KEPT);
    // Of the same code, and read by the same rules.
    let key = digest([code, include_str!("surface.rs")]);
    let known = fs::read_to_string(&kept).unwrap_or_default();
    if let Some(surface) = known.strip_prefix(&key).and_then(|rest| rest.strip_prefix(' ')) {
        return Ok(surface.into());
    }
    let files = tracked(folder)?;
    // Code that runs while others are built can be noticed in any part, unless it only sets variables.
    let mut is_built = false;
    for file in &files {
        let read = || fs::read_to_string(folder.join(file));
        if file.ends_with("Cargo.toml") {
            let text = read()?;
            is_built |= ["proc-macro", "build-dependencies"].iter().any(|word| text.contains(word));
        } else if file.ends_with("build.rs") {
            is_built |= !only_sets_variables(&read()?);
        }
    }
    let mut seen = Vec::new();
    for file in files {
        if ["spec/", "tools/", "tests/", "benches/", "examples/", ".github/"]
            .iter()
            .any(|other| file.starts_with(other))
        {
            continue;
        }
        let read = || Ok::<_, std::io::Error>(String::from_utf8_lossy(&fs::read(folder.join(&file))?).into_owned());
        let text = if file.ends_with(".rs") {
            let text = read()?;
            if is_built || file.ends_with("build.rs") { text } else { surface(&text).unwrap_or(text) }
        } else if file.ends_with("Cargo.lock") {
            let lock = read()?;
            lock.split("[[package]]").filter(|package| !package.contains("\nsource = \"git+")).collect()
        } else if is_built || file.ends_with("Cargo.toml") || file.starts_with(".cargo/") {
            read()?
        } else {
            continue;
        };
        seen.push((file, text));
    }
    let surface = digest(seen);
    // Edited since `code` was computed: then this is of no known code.
    if ship::own_code(folder)? == code {
        write(&kept, format!("{key} {surface}"))?;
    }
    Ok(surface)
}

fn only_sets_variables(script: &str) -> bool {
    let said = script.split("cargo:").skip(1).map(|said| said.trim_start_matches(':'));
    let is_plain = |said: &str| ["rerun-if-", "rustc-env="].iter().any(|plain| said.starts_with(plain));
    let others = ["OUT_DIR", "write", "create", "copy", "Command", "include", "macro", "unsafe", "print!", "cfg"];
    said.into_iter().all(is_plain) && !others.iter().any(|other| script.contains(other))
}

// Leaves out what another crate can't notice: comments, tests, private functions and the bodies of functions.
// None where the code isn't understood.
fn surface(text: &str) -> Option<String> {
    let tokens = tokens(text)?;
    let mut items = Items { tokens: &tokens, at: 0, kept: Vec::new() };
    items.read(false)?;
    (items.at == tokens.len()).then(|| items.kept.join(" "))
}

struct Items<'a> {
    tokens: &'a [&'a str],
    at: usize,
    kept: Vec<&'a str>,
}

impl<'a> Items<'a> {
    fn is(&self, after: usize, token: &str) -> bool {
        self.tokens.get(self.at + after) == Some(&token)
    }

    fn close(&self, open: usize) -> Option<usize> {
        let mut depth = 0;
        for (at, token) in self.tokens.iter().enumerate().skip(open) {
            match *token {
                "(" | "[" | "{" => depth += 1,
                ")" | "]" | "}" => depth -= 1,
                _ => {}
            }
            if depth == 0 {
                return Some(at);
            }
        }
        None
    }

    // The next of the tokens that is in no brackets.
    fn next(&self, wanted: &[&str]) -> Option<usize> {
        let mut at = self.at;
        loop {
            let token = *self.tokens.get(at)?;
            if wanted.contains(&token) {
                return Some(at);
            }
            at = if ["(", "[", "{"].contains(&token) { self.close(at)? } else { at } + 1;
        }
    }

    // Up to a semicolon, or a block without one.
    fn end(&self) -> Option<usize> {
        let end = self.next(&[";", "{"])?;
        if self.tokens[end] == "{" { self.close(end) } else { Some(end) }
    }

    fn read(&mut self, all_public: bool) -> Option<()> {
        while self.at < self.tokens.len() && !self.is(0, "}") {
            let start = self.at;
            let (mut is_test, mut is_plain) = (false, true);
            while self.is(0, "#") {
                let open = self.at + 1 + usize::from(self.is(1, "!"));
                let close = self.close(open)?;
                let said = &self.tokens[open + 1..close];
                is_test |= matches!(said, ["test"] | ["cfg", "(", "test", ")"]) && open == self.at + 1;
                is_plain &= said.first().is_some_and(|name| PLAIN.contains(name));
                self.at = close + 1;
            }
            if self.at == self.tokens.len() || self.is(0, "}") {
                self.kept.extend(&self.tokens[start..self.at]);
                break;
            }
            let mut is_public = all_public;
            if self.is(0, "pub") {
                is_public |= !self.is(1, "(");
                self.at = if self.is(1, "(") { self.close(self.at + 1)? } else { self.at } + 1;
            }
            let mut is_const = false;
            loop {
                let qualifies = |token: Option<&&str>| {
                    token.is_some_and(|t| ["fn", "unsafe", "async", "extern"].contains(t) || t.starts_with('"'))
                };
                let next = self.tokens.get(self.at + 1);
                match *self.tokens.get(self.at)? {
                    "const" if qualifies(next) => is_const = true,
                    "async" | "safe" | "default" => {}
                    "unsafe" => {}
                    "extern" if next.is_some_and(|t| t.starts_with('"')) => self.at += 1,
                    "extern" if qualifies(next) => {}
                    _ => break,
                }
                self.at += 1;
            }
            let (end, inner) = match self.tokens[self.at] {
                "fn" => {
                    let open = self.next(&[";", "{"])?;
                    let end = if self.is(open - self.at, "{") { self.close(open)? } else { open };
                    let body = &self.tokens[open..=end];
                    let reaches_out = body.iter().any(|token| ["impl", "macro_rules"].contains(token));
                    if !is_test && (reaches_out || is_const || !is_plain) {
                        self.kept.extend(&self.tokens[start..=end]);
                    } else if !is_test && is_public {
                        self.kept.extend(&self.tokens[start..open]);
                        self.kept.push(";");
                    }
                    self.at = end + 1;
                    continue;
                }
                "mod" if self.is(2, "{") => (self.at + 2, Some(false)),
                kind @ ("impl" | "trait") => {
                    let open = self.next(&[";", "{"])?;
                    let head = &self.tokens[self.at..open];
                    let of_trait = head.windows(2).any(|two| two[0] == "for" && two[1] != "<");
                    (open, (self.tokens[open] == "{").then_some(kind == "trait" || of_trait))
                }
                "struct" | "enum" | "union" | "{" => (self.end()?, None),
                "const" | "static" | "type" | "use" | "extern" | "mod" => (self.next(&[";"])?, None),
                _ => {
                    let bang = self.next(&["!", ";", "{"]).filter(|at| self.tokens[*at] == "!")?;
                    let open = bang + 1 + usize::from(!["(", "[", "{"].contains(self.tokens.get(bang + 1)?));
                    let close = self.close(open)?;
                    (close + usize::from(self.tokens[close] != "}"), None)
                }
            };
            if let (Some(all_public), false) = (inner, is_test) {
                self.kept.extend(&self.tokens[start..=end]);
                self.at = end + 1;
                self.read(all_public)?;
                self.is(0, "}").then_some(())?;
                self.kept.push("}");
                self.at += 1;
                continue;
            }
            let end = if inner.is_some() { self.close(end)? } else { end };
            let whole = self.tokens.get(start..=end)?;
            if !is_test {
                self.kept.extend(whole);
            }
            self.at = end + 1;
        }
        Some(())
    }
}

fn tokens(text: &str) -> Option<Vec<&str>> {
    let (mut found, mut at) = (Vec::new(), 0);
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    while let Some(first) = text[at..].chars().next() {
        let rest = &text[at..];
        let word = rest.find(|c| !is_word(c)).unwrap_or(rest.len());
        let after = &rest[word..];
        let size = if first.is_whitespace() || rest.starts_with("//") {
            at += if first.is_whitespace() { first.len_utf8() } else { rest.find('\n').unwrap_or(rest.len()) };
            continue;
        } else if rest.starts_with("/*") {
            let (mut depth, mut end) = (1, 2);
            while depth > 0 {
                let next = rest[end..].find("*/")?;
                let opened = rest[end..].find("/*").filter(|open| *open < next);
                depth = if opened.is_some() { depth + 1 } else { depth - 1 };
                end += opened.unwrap_or(next) + 2;
            }
            at += end;
            continue;
        } else if ["r", "br", "cr"].contains(&&rest[..word]) && after.trim_start_matches('#').starts_with('"') {
            let marks = after.len() - after.trim_start_matches('#').len();
            let end = format!("\"{}", "#".repeat(marks));
            word + marks + 1 + after[marks + 1..].find(&end)? + end.len()
        } else if &rest[..word] == "r" && after.starts_with('#') {
            let name = &after[1..];
            word + 1 + name.find(|c| !is_word(c)).unwrap_or(name.len())
        } else if after.starts_with('"') && ["", "b", "c"].contains(&&rest[..word]) {
            word + 1 + quoted(&after[1..], '"')?
        } else if after.starts_with('\'') && ["", "b"].contains(&&rest[..word]) {
            let mut inside = after[1..].chars();
            match (inside.next()?, inside.next()) {
                ('\\', _) => word + 1 + quoted(&after[1..], '\'')?,
                (one, Some('\'')) => word + 2 + one.len_utf8(),
                _ => 1 + after[1..].find(|c| !is_word(c)).unwrap_or(after.len() - 1),
            }
        } else if word > 0 {
            word
        } else {
            first.len_utf8()
        };
        found.push(&rest[..size]);
        at += size;
    }
    Some(found)
}

fn quoted(text: &str, end: char) -> Option<usize> {
    let mut is_escaped = false;
    for (at, c) in text.char_indices() {
        if c == end && !is_escaped {
            return Some(at + 1);
        }
        is_escaped = c == '\\' && !is_escaped;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const CODE: &str = r##"//! A crate.
#![allow(dead_code)]
use std::fmt::{self, Debug};
pub const TEXT: &str = "fn }"; // }
pub static RAW: &str = r#"" } "#;
pub struct One<'a, T: Debug>(&'a T);
#[derive(Clone)]
pub enum Two { A, B { c: char } }
macro_rules! make { ($n:ident) => { pub fn $n() { 1 } }; }
make!(made);
extern "C" { fn far(); }
impl<'a, T: Debug> One<'a, T> {
    pub const N: usize = { 1 + 2 };
    /// Said.
    pub fn open(&self) -> char { let _ = ('{', b'\'', '\u{7d}', "\"}"); '}' }
    fn hidden(&self) {}
}
impl<T: for<'x> Fn(&'x T)> Two { pub(crate) fn near(&self) {} }
impl fmt::Display for Two {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("x") }
}
pub trait Three { type Out; fn must(&self); fn may(&self) { /* } /* } */ */ } }
pub mod inner { pub async unsafe fn deep() {} }
pub const fn fixed() -> usize { 3 }
#[made_by::a_macro] fn special() { 4 }
#[cfg(test)]
mod tests { #[test] fn one() { assert!(true) } }
"##;

    #[test]
    fn a_build_script_that_can_add_names_is_no_plain_one() {
        let plain = "fn main() { println!(\"cargo::rerun-if-changed=src\"); println!(\"cargo::rustc-env=SOURCE=1\"); }";
        assert!(only_sets_variables(plain));
        for other in ["cargo::rustc-cfg=fast", "cargo:rustc-link-lib=z"] {
            assert!(!only_sets_variables(&plain.replace("cargo::rustc-env=SOURCE=1", other)), "{other}");
        }
        assert!(!only_sets_variables(&format!("{plain} fn more() {{ fs::write(OUT_DIR, code()); }}")));
    }

    #[test]
    fn only_what_another_crate_can_notice_changes_the_surface() {
        let before = surface(CODE).unwrap();
        for (old, new) in [
            ("//! A crate.", "//! Another."),
            ("/// Said.", "/// Said otherwise."),
            ("fn hidden(&self) {}", "fn hidden(&self) { 1; } fn more() {}"),
            ("'}' }", "'x' }"),
            ("fn near(&self)", "fn nearer(&self, n: u8)"),
            ("write_str(\"x\")", "write_str(\"y\")"),
            ("{ /* } /* } */ */ }", "{ return }"),
            ("deep() {}", "deep() { 5; }"),
            ("fn one() { assert!(true) }", "fn one() {} #[test] fn two() {}"),
        ] {
            assert!(CODE.contains(old), "{old}");
            assert_eq!(surface(&CODE.replacen(old, new, 1)).unwrap(), before, "{old}");
        }
        for (old, new) in [
            ("Debug}", "Debug, Write}"),
            ("\"fn }\"", "\"fn\""),
            ("B { c: char }", "B { c: u8 }"),
            ("{ 1 } }; }", "{ 2 } }; }"),
            ("make!(made)", "make!(other)"),
            ("fn far()", "fn near()"),
            ("{ 1 + 2 }", "{ 1 }"),
            ("fn open(&self) -> char", "fn open(&self) -> u8"),
            ("fn open", "fn opened"),
            ("One<'a, T: Debug>(", "One<'a, T>("),
            ("for Two", "for One"),
            ("fn must(&self)", "fn must(&self, n: u8)"),
            ("fn may(&self)", "fn maybe(&self)"),
            ("async unsafe", "unsafe"),
            ("{ 3 }", "{ 4 }"),
            ("special() { 4 }", "special() { 5 }"),
            ("mod inner", "mod outer"),
            ("fn hidden(&self) {}", "pub fn hidden(&self) {}"),
            ("fn hidden(&self) {}", "fn hidden(&self) { impl Three for u8 {} }"),
        ] {
            assert!(CODE.contains(old), "{old}");
            assert_ne!(surface(&CODE.replacen(old, new, 1)).unwrap(), before, "{old}");
        }
        for wrong in ["fn a() {", "}", "\"open", "what is this", "/* open"] {
            assert_eq!(surface(wrong), None, "{wrong}");
        }
    }
}
