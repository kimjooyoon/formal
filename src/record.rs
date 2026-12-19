//! How long the tools take, in one file that never grows: a few numbers for each tool in each repository.
//!
//! A new time goes into the numbers that are there, so nothing has to be collected or thrown away later. When all
//! places are taken, the tool that took the least time so far joins the others in the first place.

use std::fs::{self, File, OpenOptions};
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::time::Instant;

use crate::{Result, rules, setup};

const PLACE: usize = 32;
const NAME: usize = 16;
const PLACES: usize = rules::RECORD_BYTES as usize / PLACE;
/// A time this new counts as one part of so many in `recent`.
const RECENT: f32 = 8.0;
/// A tool is judged after so many uses, and one that took more seconds than this in all is worth some work.
const ENOUGH: u32 = 8;
const LONG: f32 = 600.0;

#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Record {
    name: [u8; NAME],
    /// How often it worked.
    worked: u32,
    failed: u32,
    /// Seconds, of all that worked, and mostly of the last ones.
    mean: f32,
    recent: f32,
}

impl Record {
    fn new(name: &str) -> Record {
        let mut record = Record::default();
        record.name.iter_mut().zip(name.bytes()).for_each(|(to, from)| *to = from);
        record
    }

    fn read(bytes: &[u8; PLACE]) -> Record {
        let number = |at: usize| <[u8; 4]>::try_from(&bytes[at..at + 4]).expect("four bytes");
        Record {
            name: bytes[..NAME].try_into().expect("a name"),
            worked: u32::from_le_bytes(number(16)),
            failed: u32::from_le_bytes(number(20)),
            mean: f32::from_le_bytes(number(24)),
            recent: f32::from_le_bytes(number(28)),
        }
    }

    fn bytes(&self) -> [u8; PLACE] {
        let mut bytes = [0; PLACE];
        bytes[..NAME].copy_from_slice(&self.name);
        let numbers =
            [self.worked.to_le_bytes(), self.failed.to_le_bytes(), self.mean.to_le_bytes(), self.recent.to_le_bytes()];
        bytes[NAME..].copy_from_slice(numbers.as_flattened());
        bytes
    }

    fn add(&mut self, seconds: Option<f32>) {
        let Some(seconds) = seconds else {
            self.failed = self.failed.saturating_add(1);
            return;
        };
        self.worked = self.worked.saturating_add(1);
        self.mean += (seconds - self.mean) / self.worked as f32;
        self.recent += (seconds - self.recent) / RECENT.min(self.worked as f32);
    }

    fn total(&self) -> f32 {
        self.mean * self.worked as f32
    }

    fn join(&mut self, other: &Record) {
        let total = self.total() + other.total();
        self.worked = self.worked.saturating_add(other.worked);
        self.failed = self.failed.saturating_add(other.failed);
        self.mean = total / self.worked.max(1) as f32;
        self.recent = self.mean;
    }

    fn name(&self) -> String {
        String::from_utf8_lossy(&self.name).trim_end_matches('\0').to_string()
    }
}

/// Does the work, and records its time under this name and that of the folder.
pub fn timed<T>(name: &str, folder: &Path, work: impl FnOnce() -> Result<T>) -> Result<T> {
    let start = Instant::now();
    let done = work();
    record(name, folder, done.is_ok().then(|| start.elapsed().as_secs_f32()));
    done
}

/// Records a time, or a failure. If it can't, the work that was timed is done all the same.
pub fn record(name: &str, folder: &Path, seconds: Option<f32>) {
    let Ok(folder) = folder.canonicalize() else { return };
    let name = format!("{name} {}", folder.file_name().unwrap_or_default().to_string_lossy());
    _ = setup::cache().and_then(|cache| {
        fs::create_dir_all(&cache)?;
        add(&open(&cache.join("times"))?, &name, seconds)
    });
}

fn open(path: &Path) -> Result<File> {
    Ok(OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path)?)
}

fn read(file: &File) -> Result<Vec<Record>> {
    let mut bytes = [0; PLACE * PLACES];
    let size = file.read_at(&mut bytes, 0)?;
    Ok(bytes[..size].as_chunks::<PLACE>().0.iter().map(Record::read).collect())
}

fn add(file: &File, name: &str, seconds: Option<f32>) -> Result<()> {
    // (it is released when the file is closed)
    file.lock()?;
    let write = |at: usize, record: &Record| file.write_all_at(&record.bytes(), (at * PLACE) as u64);
    let mut records = read(file)?;
    if records.is_empty() {
        records.push(Record::new("others"));
        write(0, &records[0])?;
    }
    let mut new = Record::new(name);
    let at = match records.iter().position(|record| record.name == new.name) {
        Some(at) => {
            new = records[at];
            at
        }
        None if records.len() < PLACES => records.len(),
        None => {
            let least = (1..PLACES).min_by(|a, b| records[*a].total().total_cmp(&records[*b].total()));
            let least = least.ok_or("no place for a record")?;
            let mut others = records[0];
            others.join(&records[least]);
            write(0, &others)?;
            least
        }
    };
    new.add(seconds);
    Ok(write(at, &new)?)
}

fn all() -> Result<Vec<Record>> {
    let path = setup::cache()?.join("times");
    if path.exists() { read(&open(&path)?) } else { Ok(Vec::new()) }
}

/// The tools that took the most time, all together.
pub fn most(shown: usize) -> Result<Vec<String>> {
    let mut records = all()?;
    records.retain(|record| record.worked + record.failed > 0);
    records.sort_by(|a, b| b.total().total_cmp(&a.total()));
    let line = |r: &Record| {
        let failed = if r.failed > 0 { format!(", {} failed", r.failed) } else { String::new() };
        format!("{}: {} times {:.3} s, lately {:.3} s{failed}", r.name(), r.worked, r.mean, r.recent)
    };
    Ok(records.iter().take(shown).map(line).collect())
}

/// The tools by purpose, and then what should be done about them.
pub fn tools(names: impl Iterator<Item = (&'static str, &'static str)>) -> Result<String> {
    Ok(judged(names, &all()?).join("\n"))
}

fn judged(names: impl Iterator<Item = (&'static str, &'static str)>, records: &[Record]) -> Vec<String> {
    let (mut lines, mut advice, mut last) = (Vec::<String>::new(), Vec::new(), "");
    for (purpose, name) in names {
        let mut sum = Record::new(name);
        // (the same tool in all repositories)
        records.iter().filter(|r| r.name().split(' ').next() == Some(name)).for_each(|r| sum.join(r));
        let (all, failed) = (sum.worked + sum.failed, sum.failed);
        if purpose != last {
            lines.push(format!("{purpose}:"));
            last = purpose;
        }
        lines.push(match all {
            0 => format!("  {name}: no record"),
            _ => format!("  {name}: {all} times, {failed} failed, {:.2} s each, {:.0} s in all", sum.mean, sum.total()),
        });
        // (a check that fails has done its work, but whoever runs it often pays for it)
        if all >= ENOUGH && failed * 4 > all {
            advice.push((sum.total(), format!("{name} fails {failed} of {all} times: say earlier what is wrong")));
        }
        if sum.total() > LONG {
            advice.push((sum.total(), format!("{name} took {:.0} s in all: make it faster or rarer", sum.total())));
        }
    }
    advice.sort_by(|a, b| b.0.total_cmp(&a.0));
    lines.extend(advice.into_iter().map(|(_, advice)| format!("improve: {advice}")));
    lines
}

/// Forgets how a tool did, in all repositories.
pub fn reset(tool: &str) -> Result<String> {
    let file = open(&setup::cache()?.join("times"))?;
    match forget(&file, tool)? {
        0 => Err(format!("there is no record of {tool}").into()),
        _ => Ok(String::new()),
    }
}

fn forget(file: &File, tool: &str) -> Result<usize> {
    file.lock()?;
    let records = read(file)?;
    let is_it = |record: &Record| record.name().split(' ').next() == Some(tool);
    let its = records.iter().enumerate().filter(|(_, record)| is_it(record));
    its.map(|(at, record)| {
        let new = Record { name: record.name, ..Record::default() };
        Ok(file.write_all_at(&new.bytes(), (at * PLACE) as u64)?)
    })
    .collect::<Result<Vec<_>>>()
    .map(|done| done.len())
}

/// Keeps a measured number, and gives the first one and the last one before it.
pub fn measured(repository: &str, name: &str, value: f32) -> Result<Option<(f32, f32)>> {
    if name.len() > NAME {
        return Err(format!("{name} is longer than {NAME} bytes").into());
    }
    let cache = setup::cache()?;
    fs::create_dir_all(&cache)?;
    keep(&open(&cache.join(format!("measured-{repository}")))?, name, value)
}

/// (`mean` is the first one here, and `recent` the last one)
fn keep(file: &File, name: &str, value: f32) -> Result<Option<(f32, f32)>> {
    file.lock()?;
    let (records, mut new) = (read(file)?, Record::new(name));
    let at = records.iter().position(|record| record.name == new.name);
    let before = at.map(|at| (records[at].mean, records[at].recent));
    if at.is_none() && records.len() == PLACES {
        return Err(format!("{PLACES} things are measured already").into());
    }
    (new.worked, new.mean, new.recent) = (1, before.map_or(value, |(first, _)| first), value);
    file.write_all_at(&new.bytes(), (at.unwrap_or(records.len()) * PLACE) as u64)?;
    Ok(before)
}

/// The tools that have become much slower.
pub fn slower() -> Result<Vec<String>> {
    let is_slower = |r: &&Record| r.worked as f32 >= 2.0 * RECENT && r.recent > 1.0 && r.recent > 2.0 * r.mean;
    let line = |r: &Record| format!("{} has become slow: {:.1} s, and {:.1} s before", r.name(), r.recent, r.mean);
    Ok(all()?.iter().filter(is_slower).map(line).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(name: &str) -> (std::path::PathBuf, File) {
        let path = std::env::temp_dir().join(format!("formal-times-{name}-{}", std::process::id()));
        _ = fs::remove_file(&path);
        (path.clone(), open(&path).unwrap())
    }

    #[test]
    fn nothing_is_lost_and_the_file_stays_small() {
        let (path, times) = file("small");
        for i in 0..5000 {
            add(&times, &format!("tool{} here", i * i % 1009), (i % 10 > 0).then_some(0.5)).unwrap();
        }
        let records = read(&times).unwrap();
        assert!(times.metadata().unwrap().len() <= rules::RECORD_BYTES);
        assert_eq!(records.iter().map(|r| r.worked).sum::<u32>(), 4500);
        assert_eq!(records.iter().map(|r| r.failed).sum::<u32>(), 500);
        assert!((records.iter().map(Record::total).sum::<f32>() - 2250.0).abs() < 1.0);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn tools_are_judged_over_all_repositories() {
        let record = |name: &str, worked, failed, mean| Record { worked, failed, mean, ..Record::new(name) };
        let records = [record("ship a", 10, 0, 50.0), record("ship b", 10, 1, 30.0), record("check a", 5, 5, 0.1)];
        let names = [("publish", "ship"), ("prove", "check"), ("prove", "gen")];
        let lines = judged(names.into_iter(), &records);
        let wanted = [
            "publish:",
            "  ship: 21 times, 1 failed, 40.00 s each, 800 s in all",
            "prove:",
            "  check: 10 times, 5 failed, 0.10 s each, 0 s in all",
            "  gen: no record",
            "improve: ship took 800 s in all: make it faster or rarer",
            "improve: check fails 5 of 10 times: say earlier what is wrong",
        ];
        assert_eq!(lines, wanted);
    }

    #[test]
    fn a_tool_is_counted_anew() {
        let (path, file) = file("reset");
        ["ship a", "ship b", "shipping a"].iter().for_each(|name| add(&file, name, Some(2.0)).unwrap());
        assert_eq!((forget(&file, "ship").unwrap(), forget(&file, "none").unwrap()), (2, 0));
        let worked: Vec<u32> = read(&file).unwrap().iter().map(|record| record.worked).collect();
        assert_eq!(worked, [0, 0, 0, 1]);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn the_first_and_the_last_number_are_kept() {
        let (path, file) = file("measured");
        let kept: Vec<_> = [9.0, 5.0, 7.0].map(|value| keep(&file, "calls", value).unwrap()).into();
        assert_eq!(kept, [None, Some((9.0, 9.0)), Some((9.0, 5.0))]);
        assert_eq!((keep(&file, "bytes", 1.0).unwrap(), read(&file).unwrap().len()), (None, 2));
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn many_can_record_at_once() {
        let (path, _) = file("many");
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| (0..200).for_each(|_| add(&open(&path).unwrap(), "test here", Some(1.0)).unwrap()));
            }
        });
        let records = read(&open(&path).unwrap()).unwrap();
        assert_eq!((records[1].worked, records[1].mean, records[1].recent), (1600, 1.0, 1.0));
        fs::remove_file(path).unwrap();
    }

    /// `cargo formal measure speed`
    #[test]
    #[ignore = "a measurement"]
    fn speed() {
        let (path, _) = file("speed");
        (0..PLACES).for_each(|i| add(&open(&path).unwrap(), &format!("tool{i} here"), Some(1.0)).unwrap());
        let start = Instant::now();
        (0..10_000).for_each(|i| add(&open(&path).unwrap(), &format!("tool{} here", i % 200), Some(1.0)).unwrap());
        println!("measured record.us {} us", start.elapsed().as_micros() as f32 / 10_000.0);
        println!("measured record.bytes {} bytes", path.metadata().unwrap().len());
        fs::remove_file(path).unwrap();
    }
}
