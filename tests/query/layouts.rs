use super::*;

const PAGES: usize = 6;
const ROOMY: usize = 200_000;
const TIGHT: usize = 20_000;
const SHORT: usize = 1;
const LONG: usize = 12;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Layout {
    // find, show and checks as they are; after an edit what is stale leaves from the middle.
    Separate,
    // One bundle, definitions first; the last one replaces the one before.
    FixedFirst,
    // Bundles that refer to the bodies sent before; all leave together when the limit is reached.
    References,
}

#[derive(Default)]
struct Totals {
    calls: usize,
    prefix: usize,
    fresh: usize,
    complete: usize,
    wrong: usize,
}

struct Reader {
    layout: Layout,
    limit: usize,
    input: Vec<String>,
    bodies: BTreeMap<String, String>,
}

impl Reader {
    // The definitions it believes and the checks it would run, or why it stopped.
    fn round(
        &mut self,
        session: &mut Session,
        changed: bool,
        calls: &mut usize,
    ) -> Result<(Vec<String>, Value), String> {
        let names = (0..PAGES).map(|i| format!("page{i}")).chain(["fee".into()]).collect::<Vec<_>>().join(" ");
        let mut asked = Vec::new();
        let mut ask = |question: &str| {
            *calls += 1;
            asked.push(format!("{question}\n"));
            let reply = session.ask(question);
            if reply.failed() { Err(reply.error().to_string()) } else { Ok(reply) }
        };
        if self.layout == Layout::Separate {
            if changed {
                self.input.retain(|text| text.starts_with("task"));
            }
            let found = ask("find page fee")?;
            let show = ask(&format!("show {names}"))?;
            let checks = ask(&format!("checks {names}"))?;
            let plan = checks.answer()["checks"].clone();
            let bodies = show.answer().as_str().unwrap().split("\n\n").map(body).collect();
            let answers = [found.text, show.text, checks.text];
            let round: Vec<String> =
                asked.into_iter().zip(answers).map(|(question, answer)| question + &answer).collect();
            if self.input.concat().len() + round.concat().len() > self.limit {
                self.input.truncate(1);
            }
            self.input.extend(round);
            return if self.input.concat().len() > self.limit { Err("too small".into()) } else { Ok((bodies, plan)) };
        }
        let have = match self.layout {
            Layout::References => self.bodies.keys().map(|id| format!("have={id} ")).collect(),
            _ => String::new(),
        };
        let mut reply = ask(&format!("bundle bytes={} {have}{names}", self.limit))?;
        if self.layout == Layout::FixedFirst || self.input.concat().len() + reply.text.len() > self.limit {
            self.input.truncate(1);
            if !have.is_empty() {
                self.bodies.clear();
                reply = ask(&format!("bundle bytes={} {names}", self.limit))?;
            }
        }
        let mut bodies = Vec::new();
        for one in reply.answer()["definitions"].as_array().unwrap() {
            let id = one["id"].as_str().unwrap();
            if let Some(text) = one["text"].as_str() {
                self.bodies.insert(id.into(), text.into());
            }
            bodies.push(self.bodies[id].clone());
        }
        let plan = reply.answer()["checks"].clone();
        self.input.push(asked.pop().unwrap() + &reply.text);
        Ok((bodies, plan))
    }
}

fn body(shown: &str) -> String {
    shown.split_once('\n').unwrap().1.into()
}

// Six rounds of the same question; before the fourth a file changes, before the fifth a dependency.
fn replay(layout: Layout, limit: usize, longer: usize) -> (Totals, Option<String>) {
    let place = Place::with(&format!("layout-{layout:?}-{limit}-{longer}"), PAGES, longer);
    let mut session = place.open();
    let mut reader = Reader { layout, limit, input: vec!["task".into()], bodies: BTreeMap::new() };
    let (mut totals, mut before) = (Totals::default(), String::new());
    for round in 0..6 {
        let changed = match round {
            3 => Some(("upper/src/page2.rs", "words", "changed words")),
            4 => Some(("lower/src/fees.rs", "n * 5", "n * 6")),
            _ => None,
        };
        if let Some((file, old, new)) = changed {
            place.edit(file, old, new);
            session = place.open();
        }
        let (bodies, plan) = match reader.round(&mut session, changed.is_some(), &mut totals.calls) {
            Ok(known) => known,
            Err(error) => return (totals, Some(error)),
        };
        let input = reader.input.concat();
        let prefix = before.bytes().zip(input.bytes()).take_while(|(a, b)| a == b).count();
        totals.prefix += prefix;
        totals.fresh += input.len() - prefix;
        before = input;
        let is_there = |i: usize| {
            let file = if i == PAGES { "lower/src/fees.rs".into() } else { format!("upper/src/page{i}.rs") };
            fs::read_to_string(place.0.join(file)).unwrap().contains(bodies[i].trim_end())
        };
        let right = bodies.len() == PAGES + 1 && (0..=PAGES).all(is_there) && plan.as_array().unwrap().len() == 2;
        totals.complete += usize::from(right);
        totals.wrong += usize::from(!right);
    }
    (totals, None)
}

const ALL: [Layout; 3] = [Layout::Separate, Layout::FixedFirst, Layout::References];

#[test]
fn repeated_questions_end_right_in_every_layout() {
    for (longer, limit) in [(SHORT, ROOMY), (LONG, ROOMY), (LONG, TIGHT)] {
        let [separate, fixed, references] = ALL.map(|layout| replay(layout, limit, longer));
        for (totals, error) in [&separate, &fixed, &references] {
            assert_eq!((totals.complete, totals.wrong, error), (6, 0, &None));
        }
        assert!(fixed.0.calls < separate.0.calls);
        assert!(fixed.0.fresh < separate.0.fresh || limit == TIGHT, "a tight limit cleans up every layout");
    }
}

#[test]
fn every_layout_ends_under_a_small_budget() {
    for layout in ALL {
        let (totals, error) = replay(layout, 700, SHORT);
        assert!(error.unwrap().starts_with("too small"), "{layout:?}");
        assert_eq!((totals.calls <= 3, totals.complete), (true, 0), "{layout:?} {}", totals.calls);
    }
}

#[test]
#[ignore = "a measurement"]
fn layouts_of_repeated_answers() {
    for (size, longer, limit) in [("short", SHORT, ROOMY), ("long", LONG, ROOMY), ("long-tight", LONG, TIGHT)] {
        for layout in ALL {
            let (totals, error) = replay(layout, limit, longer);
            let name = format!("layout.{size}.{layout:?}").to_lowercase();
            measured(&format!("{name}.new"), totals.fresh, "bytes");
            measured(&format!("{name}.input"), totals.fresh + totals.prefix, "bytes");
            measured(&format!("{name}.calls"), totals.calls, "calls");
            measured(&format!("{name}.wrong"), totals.wrong, "rounds");
            println!("answered {name} common prefix = {} bytes", totals.prefix);
            println!("answered {name} complete = {} of 6, {}", totals.complete, error.as_deref().unwrap_or("no error"));
            println!("answered {name} under 700 bytes = {}", replay(layout, 700, longer).1.unwrap());
        }
    }
}
