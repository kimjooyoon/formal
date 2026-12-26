use std::hash::{DefaultHasher, Hash, Hasher};

use serde_json::json;

use super::*;

const SCENARIOS: [&str; 4] = ["single", "narrow", "distinct", "repeated"];
const PHASES: [&str; 4] = ["start", "index", "walk", "write"];
const PAGES: usize = 200;
const ROUNDS: usize = 9;
// KiB
const BUDGET: u64 = 64 * 1024;
const NOISE: f64 = 1.1;

#[derive(Clone, Default)]
struct Scenario {
    // Microseconds of each of PHASES.
    phases: [u64; 4],
    memory: u64,
    answers: u64,
}

impl Scenario {
    // A session that is open already has started and has its index.
    fn repeated_part(&self) -> u64 {
        self.phases[2] + self.phases[3]
    }
}

type Row = BTreeMap<String, Scenario>;

fn to_json(row: &Row) -> Value {
    let one = |one: &Scenario| json!({"phases":one.phases,"memory":one.memory,"answers":one.answers});
    row.iter().map(|(name, scenario)| (name.clone(), one(scenario))).collect::<serde_json::Map<_, _>>().into()
}

fn from_json(row: &Value) -> Row {
    let one = |one: &Value| Scenario {
        phases: std::array::from_fn(|at| one["phases"][at].as_u64().unwrap()),
        memory: one["memory"].as_u64().unwrap(),
        answers: one["answers"].as_u64().unwrap(),
    };
    row.as_object().unwrap().iter().map(|(name, scenario)| (name.clone(), one(scenario))).collect()
}

// Why `after` is not the next baseline: nothing if it is. Each path is asked for alone, since no use is recorded
// that says how often each is taken.
fn against(before: &Row, after: &Row) -> Vec<String> {
    let mut why = Vec::new();
    for (name, old) in before {
        let Some(new) = after.get(name) else {
            why.push(format!("{name} not measured"));
            continue;
        };
        if new.answers != old.answers {
            why.push(format!("{name} answers differently"));
        }
        if new.repeated_part() as f64 > old.repeated_part() as f64 * NOISE {
            why.push(format!("{name} slower: {} to {} us", old.repeated_part(), new.repeated_part()));
        }
        if new.memory > BUDGET {
            why.push(format!("{name} over memory: {} KiB", new.memory));
        }
    }
    let total = |row: &Row| row.values().flat_map(|one| one.phases).sum::<u64>();
    if total(after) >= total(before) {
        why.push(format!("total not lower: {} to {} us", total(before), total(after)));
    }
    why
}

// The slowest phase of each scenario, which is where to look next.
fn next(row: &Row) -> BTreeMap<&str, &'static str> {
    let most = |one: &Scenario| PHASES[(0..PHASES.len()).max_by_key(|at| one.phases[*at]).unwrap()];
    row.iter().map(|(name, one)| (name.as_str(), most(one))).collect()
}

fn row(times: [[u64; 4]; 4]) -> Row {
    let one = |(name, phases): (&str, [u64; 4])| (name.to_string(), Scenario { phases, memory: 9000, answers: 7 });
    SCENARIOS.into_iter().zip(times).map(one).collect()
}

#[test]
fn faster_repeats_dont_hide_a_slower_narrow_path() {
    let before = row([[900, 400, 20, 5], [900, 400, 60, 10], [900, 400, 300, 90], [900, 400, 5000, 50]]);
    let faster = row([[900, 400, 20, 5], [900, 400, 60, 10], [900, 400, 300, 90], [900, 400, 100, 50]]);
    assert_eq!(against(&before, &faster), [""; 0]);
    let hidden = row([[900, 400, 20, 5], [900, 400, 160, 10], [900, 400, 300, 90], [900, 400, 100, 50]]);
    assert_eq!(against(&before, &hidden), ["narrow slower: 70 to 170 us"]);
    assert_eq!(against(&before, &before), ["total not lower: 10735 to 10735 us"]);

    let mut other = faster.clone();
    other.get_mut("single").unwrap().answers = 8;
    other.get_mut("distinct").unwrap().memory = BUDGET + 1;
    other.remove("narrow");
    let why = against(&before, &other);
    assert_eq!(why[..2], ["distinct over memory: 65537 KiB", "narrow not measured"]);
    assert_eq!(why[2..], ["single answers differently"]);

    assert_eq!(next(&before)["repeated"], "walk");
    assert_eq!(next(&faster)["repeated"], "start");
    assert_eq!(to_json(&from_json(&to_json(&before))), to_json(&before));
}

#[test]
fn a_session_tells_its_phases_since_the_last_time() {
    let place = Place::new("phases", 2);
    let mut session = place.open();
    session.ask("show fee");
    session.ask("show fee");
    let first = session.ask("phases").answer().clone();
    assert_eq!(first["answers"], 2);
    assert_eq!(first["indexed"].as_object().unwrap().len(), 2);
    assert!(first["bytes"].as_u64().unwrap() > 0 && first["index"].as_u64().unwrap() > 0);
    let next = session.ask("phases").answer().clone();
    assert!(next.as_object().unwrap().values().all(|of| *of == 0 || *of == json!({})), "{next}");
}

fn questions(place: &Place) -> [(&'static str, String); 4] {
    let many: String = (0..64).map(|i| format!("pub fn many{i}() {{}}\n\n")).collect();
    place.write("upper/src/many.rs", &many);
    let test = "#[test]\nfn one_of_many() {\n    many7();\n}\n";
    place.write("upper/tests/many.rs", test);
    git(&place.0.join("upper"), &["add", "."]);
    git(&place.0.join("upper"), &["commit", "-qm", "many"]);
    let all = |name: &str, count: usize| (0..count).map(|i| format!("{name}{i}")).collect::<Vec<_>>().join(" ");
    [
        ("single", "checks-map page7".into()),
        ("narrow", format!("checks-map {}", all("many", 64))),
        ("distinct", format!("checks-map {}", all("page", PAGES))),
        ("repeated", format!("checks-map {}", ["fees::fee"; 1000].join(" "))),
    ]
}

fn measure(place: &Place, question: &str) -> Scenario {
    let mut best = Scenario { phases: [u64::MAX; 4], ..Scenario::default() };
    for _ in 0..ROUNDS {
        let start = Instant::now();
        let mut session = place.open_as_is();
        assert!(!session.ask("show alone").failed());
        let ready = start.elapsed().as_micros() as u64;
        let of = |phases: &Value, keys: &[&str]| keys.iter().map(|key| phases[key].as_u64().unwrap()).sum::<u64>();
        let first = session.ask("phases").answer().clone();
        assert_eq!(first["indexed"], json!({}));
        let index = of(&first, &["sources", "index", "read"]);
        let reply = session.ask(question);
        assert!(!reply.failed());
        let then = session.ask("phases").answer().clone();
        let phases = [ready.saturating_sub(index), index, of(&then, &["check", "answer"]), of(&then, &["write"])];
        best.phases = std::array::from_fn(|at| best.phases[at].min(phases[at]));
        let mut hasher = DefaultHasher::new();
        reply.text.hash(&mut hasher);
        best.answers = hasher.finish() >> 1;
    }
    best.memory = place.open_as_is().memory(&[question.to_string()]);
    best
}

#[test]
#[ignore = "a measurement"]
fn next_bottleneck() {
    let place = Place::new("phases-each", PAGES);
    let questions = questions(&place);
    place.open().ask("show alone");
    let now: Row = questions.iter().map(|(name, question)| (name.to_string(), measure(&place, question))).collect();
    for name in SCENARIOS {
        let one = &now[name];
        PHASES.iter().zip(one.phases).for_each(|(phase, time)| measured(&format!("phases.{name}.{phase}"), time, "us"));
        measured(&format!("phases.{name}.memory"), one.memory, "KiB");
        println!("answered phases.{name}.next = {}", next(&now)[name]);
    }
    let mut session = place.open_as_is();
    session.ask("show alone");
    let mut check = || {
        session.ask("phases");
        session.ask("show alone");
        session.ask("phases").answer()["check"].as_u64().unwrap()
    };
    measured("phases.check", (0..100).map(|_| check()).min().unwrap(), "us");
    // Every row is kept, also those that are no baseline.
    let home = || Some(PathBuf::from(std::env::var_os("HOME")?).join(".cache"));
    let cache = std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from).or_else(home).unwrap();
    let folder = cache.join("formal");
    fs::create_dir_all(&folder).unwrap();
    let kept = folder.join("phases.jsonl");
    let rows = fs::read_to_string(&kept).unwrap_or_default();
    let mut rows = rows.lines().map(|line| serde_json::from_str::<Value>(line).unwrap());
    let baseline = rows.rfind(|row| row["rejected"] == json!([]));
    let why = baseline.map(|row| against(&from_json(&row["scenarios"]), &now)).unwrap_or_default();
    let commit = git(Path::new(env!("CARGO_MANIFEST_DIR")), &["describe", "--always", "--dirty", "--exclude", "*"]);
    let row = json!({"commit":commit.trim(),"rejected":why,"scenarios":to_json(&now)});
    writeln!(fs::OpenOptions::new().create(true).append(true).open(&kept).unwrap(), "{row}").unwrap();
    println!("answered phases.baseline = {}", if why.is_empty() { "this".into() } else { why.join("; ") });
}
