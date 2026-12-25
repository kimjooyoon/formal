mod boundary;
mod budget;
mod fresh;
mod handoff;
mod index;
mod layouts;
mod phases;
mod real;
mod scope;
mod symbols;
mod worktree;

use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::Instant;

use serde_json::{Value, json};

struct Reply {
    text: String,
    value: Value,
    micros: u128,
}

impl Reply {
    fn answer(&self) -> &Value {
        assert!(self.value.get("error").is_none(), "{}", self.text);
        &self.value["answer"]
    }

    // The answer as text, to look for what is somewhere in it.
    fn said(&self) -> String {
        self.answer().to_string()
    }

    // The fault, and its code.
    fn fault(&self) -> (&str, &Value) {
        (self.value["error"].as_str().unwrap_or_else(|| panic!("{}", self.text)), &self.value)
    }

    fn failed(&self) -> bool {
        self.value.get("error").is_some()
    }
}

struct Session {
    child: Child,
    input: Option<ChildStdin>,
    output: BufReader<ChildStdout>,
}

impl Session {
    fn open(folder: &Path, envs: &[(&str, String)]) -> Session {
        let mut command = Command::new(env!("CARGO_BIN_EXE_formal"));
        command.args(["query", "-"]).current_dir(folder).envs(envs.iter().cloned()).env_remove("FORMAL_ROOT");
        let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        let (input, output) = (child.stdin.take(), BufReader::new(child.stdout.take().unwrap()));
        Session { child, input, output }
    }

    fn ask(&mut self, question: &str) -> Reply {
        let start = Instant::now();
        writeln!(self.input.as_mut().unwrap(), "{question}").unwrap();
        let mut text = String::new();
        self.output.read_line(&mut text).unwrap();
        let micros = start.elapsed().as_micros();
        let value = serde_json::from_str(&text).unwrap_or_else(|e| panic!("{question}: {e}: {text:?}"));
        Reply { text, value, micros }
    }

    // The most resident memory of the process alone, in KiB, looked at again and again until the last answer.
    fn memory(mut self, questions: &[String]) -> u64 {
        let id = self.child.id().to_string();
        let done = AtomicBool::new(false);
        std::thread::scope(|scope| {
            let watch = scope.spawn(|| {
                let mut most = 0;
                while !done.load(Relaxed) {
                    let said = Command::new("ps").args(["-o", "rss=", "-p", &id]).output().unwrap().stdout;
                    most = most.max(String::from_utf8_lossy(&said).trim().parse().unwrap_or(0));
                }
                most
            });
            questions.iter().for_each(|question| _ = self.ask(question));
            std::thread::sleep(std::time::Duration::from_millis(50));
            done.store(true, Relaxed);
            watch.join().unwrap()
        })
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        drop(self.input.take());
        _ = self.child.wait();
    }
}

struct Place(PathBuf);

impl Drop for Place {
    fn drop(&mut self) {
        _ = fs::remove_dir_all(&self.0);
    }
}

fn git(folder: &Path, args: &[&str]) -> String {
    let name = ["-c", "user.name=test", "-c", "user.email=test@localhost"];
    let done = Command::new("git").current_dir(folder).args(name).args(args).output().unwrap();
    assert!(done.status.success(), "{args:?}: {}", String::from_utf8_lossy(&done.stderr));
    String::from_utf8(done.stdout).unwrap()
}

const FEES: &str = "/// What is kept.
pub fn fee(n: u64) -> u64 {
    n * 5
}

pub fn twice(n: u64) -> u64 {
    fee(n) * 2
}

pub fn alone() {}

pub fn dup(n: u64) -> u64 {
    n
}
";
const LOGS: &str = "pub struct Log<T>(T);

impl<T> Log<T> {
    pub fn entry(&self) -> u64 {
        dup(1)
    }
}

impl Plain {
    pub fn entry(&self) -> u64 {
        2
    }
}

pub fn dup(n: u64) -> u64 {
    n + 1
}
";

// Two repositories: `upper` has `pages` files, each with a function that uses `lower` and a test.
impl Place {
    fn new(name: &str, pages: usize) -> Place {
        Place::with(name, pages, 1)
    }

    fn with(name: &str, pages: usize, longer: usize) -> Place {
        let root = std::env::temp_dir().join(format!("formal-query-{name}-{}", std::process::id()));
        _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let place = Place(root.canonicalize().unwrap());
        let mut lib = String::new();
        let mut tests = String::new();
        for i in 0..pages {
            lib += &format!("pub mod page{i};\n");
            let filler = format!("    // {}\n", "words of page ".repeat(4)).repeat((2 + i % 5) * longer);
            let page = format!("pub fn page{i}() -> u64 {{\n{filler}    lower::fees::twice({i})\n}}\n");
            place.write(&format!("upper/src/page{i}.rs"), &page);
            tests += &format!("#[test]\nfn page{i}_is_right() {{\n    page{i}();\n}}\n\n");
        }
        place.write("lower/src/lib.rs", "pub mod fees;\npub mod logs;\n");
        place.write("lower/src/fees.rs", FEES);
        place.write("lower/src/logs.rs", LOGS);
        place.write("upper/src/lib.rs", &lib);
        place.write("upper/tests/pages.rs", &tests);
        let mut known = String::new();
        for (name, uses) in [("lower", ""), ("upper", "lower")] {
            let source = match uses {
                "" => String::new(),
                uses => {
                    format!("\n[[package]]\nname = \"{uses}\"\nsource = \"git+https://github.com/owner/{uses}#1\"\n")
                }
            };
            place.write(&format!("{name}/Cargo.toml"), &format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\n"));
            place.write(&format!("{name}/Cargo.lock"), &format!("version = 4\n{source}"));
            place.write(&format!("{name}/.gitignore"), "target\nindex.scip\n");
            let folder = place.0.join(name);
            git(&folder, &["init", "-q", "-b", "main"]);
            git(&folder, &["remote", "add", "origin", &format!("https://github.com/owner/{name}")]);
            git(&folder, &["add", "."]);
            git(&folder, &["commit", "-q", "-m", "first"]);
            known += &format!("{}\n", folder.display());
        }
        place.write("cache/formal/builds", &known);
        place.write("rust-analyzer", "#!/bin/sh\ncp index.scip \"$4\"\n");
        fs::set_permissions(place.0.join("rust-analyzer"), fs::Permissions::from_mode(0o755)).unwrap();
        place
    }

    fn write(&self, file: &str, text: &str) {
        let path = self.0.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn edit(&self, file: &str, old: &str, new: &str) {
        let text = fs::read_to_string(self.0.join(file)).unwrap();
        assert!(text.contains(old), "{file}: {old}");
        self.write(file, &text.replacen(old, new, 1));
    }

    fn envs(&self) -> Vec<(&'static str, String)> {
        let path = format!("{}:{}", self.0.display(), std::env::var("PATH").unwrap());
        vec![("PATH", path), ("XDG_CACHE_HOME", self.0.join("cache").display().to_string())]
    }

    fn open(&self) -> Session {
        self.open_in("upper")
    }

    fn open_in(&self, repo: &str) -> Session {
        self.index(repo);
        Session::open(&self.0.join(repo), &self.envs())
    }

    fn open_as_is(&self) -> Session {
        Session::open(&self.0.join("upper"), &self.envs())
    }

    // What rust-analyzer would say of the sources as they are now.
    fn index(&self, repo: &str) {
        let folders = [("lower", self.0.join("lower")), ("upper", self.0.join("upper"))];
        index(
            &folders
                .map(|(name, folder)| if repo.starts_with(name) { (name, self.0.join(repo)) } else { (name, folder) }),
        );
    }
}

struct Definition {
    package: String,
    file: String,
    module: String,
    name: String,
    symbol: String,
    lines: (usize, usize),
}

fn sources(folder: &Path) -> Vec<(String, String)> {
    let mut all = Vec::new();
    for part in ["src", "tests"] {
        let Ok(entries) = fs::read_dir(folder.join(part)) else { continue };
        for entry in entries {
            let file = format!("{part}/{}", entry.unwrap().file_name().display());
            all.push((file.clone(), fs::read_to_string(folder.join(file)).unwrap()));
        }
    }
    all.sort();
    all
}

fn varint(mut n: usize) -> Vec<u8> {
    let mut bytes = Vec::new();
    while n > 127 {
        bytes.push(n as u8 | 128);
        n >>= 7;
    }
    bytes.push(n as u8);
    bytes
}

fn field(number: u8, bytes: &[u8]) -> Vec<u8> {
    [vec![number << 3 | 2], varint(bytes.len()), bytes.to_vec()].concat()
}

// Stands in for rust-analyzer: functions by name, calls by `name(`, enough for these sources.
fn index(folders: &[(&str, PathBuf)]) {
    let mut definitions = Vec::<Definition>::new();
    for (package, folder) in folders {
        for (file, text) in sources(folder) {
            let module = file.strip_prefix("src/").unwrap_or("lib").trim_end_matches(".rs").to_string();
            let within = if module == "lib" { String::new() } else { format!("{module}/") };
            let (lines, mut owner) = (text.lines().collect::<Vec<_>>(), String::new());
            for (at, line) in lines.iter().enumerate() {
                if let Some(of) = line.strip_prefix("impl") {
                    let of = of.strip_prefix("<T>").unwrap_or(of).trim().trim_end_matches(" {");
                    owner = format!("impl#[`{of}`]");
                } else if *line == "}" {
                    owner.clear();
                }
                let start = line.trim_start().trim_start_matches("pub ");
                let Some(name) = start.strip_prefix("fn ").and_then(|rest| rest.split('(').next()) else { continue };
                let end = format!("{}}}", &line[..line.len() - line.trim_start().len()]);
                let last = if line.ends_with('}') { at } else { (at..).find(|at| lines[*at] == end).unwrap() };
                definitions.push(Definition {
                    package: package.to_string(),
                    file: file.clone(),
                    module: module.clone(),
                    name: name.into(),
                    symbol: format!("rust-analyzer cargo {package} 0.1.0 {within}{owner}{name}()."),
                    lines: (at, last),
                });
            }
        }
    }
    let mut named = BTreeMap::<&str, Vec<&Definition>>::new();
    definitions.iter().for_each(|one| named.entry(&one.name).or_default().push(one));
    for (package, folder) in folders {
        let mut index = Vec::new();
        for (file, text) in sources(folder) {
            let mut document = field(1, file.as_bytes());
            let mut add = |line: usize, column: usize, symbol: &str, whole: Option<(usize, usize)>| {
                let range = [varint(line), varint(column), varint(column + 1)].concat();
                let mut found = [field(1, &range), field(2, symbol.as_bytes())].concat();
                if let Some((first, last)) = whole {
                    found.extend([24, 1]);
                    found.extend(field(7, &[varint(first), varint(0), varint(last), varint(1)].concat()));
                }
                document.extend(field(2, &found));
            };
            for one in definitions.iter().filter(|one| one.package == *package && one.file == file) {
                add(one.lines.0, 0, &one.symbol, Some(one.lines));
            }
            for (at, line) in text.lines().enumerate().filter(|(_, line)| !line.trim_start().starts_with("//")) {
                for (column, _) in line.match_indices('(') {
                    let before = &line[..column];
                    let start = before.rfind(|c: char| !c.is_alphanumeric() && c != '_').map_or(0, |at| at + 1);
                    if before[..start].ends_with("fn ") {
                        continue;
                    }
                    let Some(all) = named.get(&before[start..]) else { continue };
                    let is_its = |one: &&&Definition| before[..start].ends_with(&format!("{}::", one.module));
                    let is_near = |one: &&&Definition| one.package == *package && one.file == file;
                    let used = all.iter().find(is_its).or(all.iter().find(is_near)).unwrap_or(&all[0]);
                    add(at, start, &used.symbol, None);
                }
            }
            index.extend(field(2, &document));
        }
        fs::write(folder.join("index.scip"), index).unwrap();
    }
}

// While this is open, `cargo formal clean` leaves the folder of builds around it alone.
fn held(folder: &Path) -> fs::File {
    fs::create_dir_all(folder).unwrap();
    let lock = fs::File::create(folder.join(".cargo-measurement-lock")).unwrap();
    lock.lock().unwrap();
    lock
}

fn percentile(times: &mut [u128], percent: usize) -> u128 {
    times.sort_unstable();
    times[(times.len() * percent).div_ceil(100).max(1) - 1]
}

fn measured(name: &str, value: impl std::fmt::Display, unit: &str) {
    println!("measured {name} {value} {unit}");
}

// What `show` answers, made again from what `show-each` or `bundle` answered.
fn shown(answer: &Value) -> Value {
    if answer.is_array() {
        return answer.clone();
    }
    let definitions = answer["definitions"].as_array().unwrap();
    let one = |at: &Value| {
        let one = &definitions[at.as_u64().unwrap() as usize];
        let place = one["id"].as_str().unwrap().split_once('~').unwrap().0;
        json!([place, one["text"]])
    };
    let refs = answer["refs"].as_array().unwrap().iter().flat_map(|refs| refs.as_array().unwrap());
    refs.map(one).collect()
}

// (repo/file, name, line, distance)
type Row = (String, String, u64, u64);

fn rows(of: &Value) -> Vec<Row> {
    let of = of.as_object().unwrap().iter();
    let mut rows: Vec<Row> = of
        .flat_map(|(file, rows)| rows.as_array().unwrap().iter().map(move |row| (file, row)))
        .map(|(file, row)| {
            (file.clone(), row[0].as_str().unwrap().into(), row[1].as_u64().unwrap(), row[2].as_u64().unwrap())
        })
        .collect();
    rows.sort();
    rows
}
