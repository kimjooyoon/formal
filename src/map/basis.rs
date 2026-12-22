use std::fs;
use std::path::PathBuf;

use serde::Serialize;

use super::{Answer, Map, Plan};
use crate::{Result, digest, git, ship};

const LOCK: &str = "Cargo.lock";

// A plan for the next agent, and what it was made from. A plan is no result: nothing has run for it.
#[derive(Serialize)]
pub(super) struct Handoff<'a> {
    basis: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    changed: Vec<String>,
    plan: Plan<'a>,
    ran: bool,
}

#[derive(Serialize)]
pub(super) struct Current {
    current: bool,
    ran: bool,
}

// REPO:HEAD:PATCH:LOCK,..;NAME,.. where PATCH is of all that isn't committed besides Cargo.lock.
struct Basis {
    repos: Vec<[String; 4]>,
    names: Vec<String>,
}

impl Basis {
    fn text(&self) -> String {
        let repos = self.repos.iter().map(|repo| repo.join(":")).collect::<Vec<_>>();
        format!("{};{}", repos.join(","), self.names.join(","))
    }

    fn read(text: &str) -> Option<Basis> {
        let (repos, names) = text.split_once(';')?;
        let repo = |one: &str| one.split(':').map(String::from).collect::<Vec<_>>().try_into().ok();
        Some(Basis {
            repos: repos.split(',').map(repo).collect::<Option<_>>()?,
            names: names.split(',').filter(|name| !name.is_empty()).map(String::from).collect(),
        })
    }

    fn changed_since(&self, before: &Basis) -> Vec<String> {
        let mut changed = Vec::new();
        for now in &self.repos {
            let Some(before) = before.repos.iter().find(|repo| repo[0] == now[0]) else {
                changed.push(format!("{} added", now[0]));
                continue;
            };
            for (at, what) in ["HEAD", "patch", LOCK].iter().enumerate() {
                if now[at + 1] != before[at + 1] {
                    changed.push(format!("{} {what}", now[0]));
                }
            }
        }
        let gone = before.repos.iter().filter(|repo| self.repos.iter().all(|now| now[0] != repo[0]));
        changed.extend(gone.map(|repo| format!("{} gone", repo[0])));
        changed
    }
}

impl Map {
    pub(super) fn handoff(&mut self, names: &[&str]) -> Result<Answer<'_>> {
        let basis = self.basis(names)?;
        self.planned(basis, Vec::new())
    }

    // A plan stands only while all that it was made from is as it was. Else there is a new one.
    pub(super) fn reuse(&mut self, basis: Option<&str>) -> Result<Answer<'_>> {
        let Some(before) = basis.and_then(Basis::read) else {
            let basis = self.basis(&[])?;
            return self.planned(basis, vec!["no basis".into()]);
        };
        let names: Vec<_> = before.names.iter().map(String::as_str).collect();
        let now = self.basis(&names)?;
        let changed = now.changed_since(&before);
        if changed.is_empty() {
            return Ok(Answer::Current(Current { current: true, ran: false }));
        }
        self.planned(now, changed)
    }

    // The basis is taken before the files are read: an edit in between makes the basis old, never the plan.
    fn planned(&mut self, basis: Basis, changed: Vec<String>) -> Result<Answer<'_>> {
        self.refresh();
        let names: Vec<_> = basis.names.iter().map(String::as_str).collect();
        let plan = if names.is_empty() {
            self.pending()?
        } else {
            self.ensure_index(false)?;
            self.tests(&names, true)?
        };
        Ok(Answer::Handoff(Box::new(Handoff { basis: basis.text(), changed, plan, ran: false })))
    }

    fn basis(&self, names: &[&str]) -> Result<Basis> {
        let one = |name: &String, folder: &PathBuf| -> Result<[String; 4]> {
            let head = git(folder, &["rev-parse", "HEAD"])?;
            let diff =
                ["diff", "HEAD", "--binary", "--no-ext-diff", "--no-textconv", "--", ".", ":(exclude)Cargo.lock"];
            let mut patch = vec![git(folder, &diff)?.into_bytes()];
            let new = git(folder, &["ls-files", "-z", "--others", "--exclude-standard"])?;
            for file in new.split_terminator('\0').filter(|file| *file != LOCK) {
                let path = folder.join(file);
                let is_file = fs::symlink_metadata(&path)?.is_file();
                let bytes = if is_file { fs::read(&path)? } else { format!("{:?}", fs::read_link(&path)).into_bytes() };
                patch.extend([file.as_bytes().to_vec(), bytes]);
            }
            let short = |text: String| text.chars().take(16).collect::<String>();
            let lock = digest([fs::read(folder.join(LOCK))?]);
            Ok([name.clone(), short(head), short(digest(patch)), short(lock)])
        };
        let jobs = self.folders.iter().map(|(name, folder)| move || one(name, folder)).collect();
        Ok(Basis { repos: ship::side_by_side(jobs)?, names: names.iter().map(|name| name.to_string()).collect() })
    }
}
