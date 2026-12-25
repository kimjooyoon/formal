use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::time::Instant;

const SESSIONS: usize = 8;
const ROUNDS: usize = 10;

#[derive(Default)]
struct Seen {
    answers: Vec<String>,
    ready: Vec<u128>,
    group: Vec<u64>,
    largest: Vec<u64>,
}

fn kib(process: u32) -> u64 {
    let said = Command::new("ps").args(["-o", "rss=", "-p", &process.to_string()]).output().unwrap();
    String::from_utf8(said.stdout).unwrap().trim().parse().unwrap()
}

// Each session asks one question, and all stay open until the memory is read.
fn round(processes: usize, questions: &[String], seen: &mut Seen) {
    let start = Instant::now();
    let open = |_| {
        let mut graph = Command::new(env!("CARGO_BIN_EXE_formal"));
        graph.current_dir(env!("CARGO_MANIFEST_DIR")).args(["graph", "-"]).env_remove("FORMAL_ROOT");
        let mut child = graph.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        let said = BufReader::new(child.stdout.take().unwrap());
        (child, said)
    };
    let mut all: Vec<_> = (0..processes).map(open).collect();
    seen.answers.clear();
    for (at, question) in questions.iter().enumerate() {
        let (child, said) = &mut all[at % processes];
        writeln!(child.stdin.as_mut().unwrap(), "{question}").unwrap();
        let mut answer = String::new();
        said.read_line(&mut answer).unwrap();
        assert!(serde_json::from_str::<serde_json::Value>(&answer).unwrap()["answer"].is_object(), "{answer}");
        seen.answers.push(answer);
    }
    seen.ready.push(start.elapsed().as_micros() / questions.len() as u128);
    let sizes: Vec<u64> = all.iter().map(|(child, _)| kib(child.id())).collect();
    seen.group.push(sizes.iter().sum());
    seen.largest.push(*sizes.iter().max().unwrap());
    for (mut child, _) in all {
        drop(child.stdin.take());
        assert!(child.wait().unwrap().success());
    }
}

fn number<T: Ord + ToString>(name: &str, unit: &str, values: &[T]) {
    let raw = values.iter().map(T::to_string).collect::<Vec<_>>().join(",");
    println!("measured graph.{name} {} {unit} raw={raw}", values.iter().min().unwrap().to_string());
}

#[test]
#[ignore = "a measurement"]
fn graph_sessions() {
    let graph = include_str!("../spec/graph.json");
    let graph: serde_json::Value = serde_json::from_str(graph).unwrap();
    let ids = graph["nodes"].as_array().unwrap().iter().map(|node| node["id"].as_str().unwrap().to_string());
    let questions: Vec<String> = ids.take(SESSIONS).collect();
    assert_eq!(questions.len(), SESSIONS);
    let modes = [("alone", SESSIONS), ("shared", 1)];
    let mut seen = [Seen::default(), Seen::default()];
    for at in 0..ROUNDS {
        for mode in [at % 2, 1 - at % 2] {
            round(modes[mode].1, &questions, &mut seen[mode]);
        }
    }
    for ((mode, processes), seen) in modes.into_iter().zip(seen) {
        println!("under mode={mode} processes={processes} sessions={SESSIONS} at_once=1 span=start-to-last-answer");
        number("ready", "us/session", &seen.ready);
        number("memory", "KiB/group", &seen.group);
        number("largest", "KiB/process", &seen.largest);
        for (question, answer) in questions.iter().zip(&seen.answers) {
            let mut hash = DefaultHasher::new();
            answer.hash(&mut hash);
            println!("answered graph.{question} = {:016x}", hash.finish());
        }
    }
}
