use std::fmt;
use std::path::Path;

use serde_json::{Value, json};

// An error is data as an answer is: {"error":CODE, the facts, "_links":{"next":{"argv":[..]}}}. What other programs
// and the system say about it is in `said`.
#[derive(Clone, Debug, PartialEq)]
pub struct Fault {
    pub said: Value,
    // The tool worked, and the answer is no: not a failed call.
    pub is_answer: bool,
}

macro_rules! fault {
    ($code:literal $(, $fact:literal: $value:expr)* $(,)?) => {
        $crate::fault::Fault::new(serde_json::json!({"error": $code $(, $fact: $value)*}))
    };
}
pub(crate) use fault;

impl Fault {
    pub fn new(said: Value) -> Fault {
        Fault { said, is_answer: false }
    }

    // What another call has said: its fault, or a text.
    pub fn read(text: &str) -> Fault {
        match serde_json::from_str::<Value>(text) {
            Ok(said) if said["error"].is_string() => Fault::new(said),
            _ => fault!("said", "said": text.trim()),
        }
    }

    pub fn is(&self, code: &str) -> bool {
        self.said["error"] == code
    }

    pub fn answer(self) -> Fault {
        Fault { is_answer: true, ..self }
    }

    // Whoever is nearer to the fault knows better: a fact that is there stays.
    pub fn with(mut self, fact: &str, value: impl serde::Serialize) -> Fault {
        if self.said[fact].is_null() {
            self.said[fact] = json!(value);
        }
        self
    }

    pub fn next(self, formal: &[&str]) -> Fault {
        self.then(&[&["cargo", "formal"], formal].concat())
    }

    pub fn then(mut self, argv: &[&str]) -> Fault {
        self.said["_links"]["next"] = json!({"argv":argv});
        self
    }

    pub fn all(mut faults: Vec<Fault>) -> Fault {
        let mut seen = Vec::new();
        faults.retain(|fault| {
            !seen.contains(&fault.said) && {
                seen.push(fault.said.clone());
                true
            }
        });
        match faults.len() {
            1 => faults.remove(0),
            _ => fault!("several", "errors": seen),
        }
    }
}

impl fmt::Display for Fault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.said.fmt(f)
    }
}

macro_rules! from {
    ($($code:literal: $error:ty),*) => {
        $(impl From<$error> for Fault {
            fn from(error: $error) -> Fault {
                fault!($code, "said": error.to_string())
            }
        })*
    };
}
from!("io": std::io::Error, "json": serde_json::Error, "utf8": std::string::FromUtf8Error, "utf8": std::str::Utf8Error,
    "number": std::num::ParseIntError, "number": std::num::ParseFloatError, "clock": std::time::SystemTimeError);

// Only tests make a fault from a text.
#[cfg(test)]
impl From<&str> for Fault {
    fn from(code: &str) -> Fault {
        Fault::new(json!({"error":code}))
    }
}

pub trait At<T> {
    fn at(self, fact: &str, value: impl serde::Serialize) -> Result<T, Fault>;
}

impl<T, E: Into<Fault>> At<T> for Result<T, E> {
    fn at(self, fact: &str, value: impl serde::Serialize) -> Result<T, Fault> {
        self.map_err(|error| error.into().with(fact, value))
    }
}

// A file that can't be read is named.
pub fn text_of(path: impl AsRef<Path>) -> Result<String, Fault> {
    std::fs::read_to_string(&path).at("file", path.as_ref())
}

#[test]
fn a_fault_is_one_value_with_a_code() {
    let one = fault!("no_name", "name": "a").with("name", "b").with("file", "f").next(&["find", "a"]);
    let wanted =
        r#"{"_links":{"next":{"argv":["cargo","formal","find","a"]}},"error":"no_name","file":"f","name":"a"}"#;
    assert_eq!(one.to_string(), wanted);
    assert_eq!(Fault::read(wanted), one);
    assert_eq!(Fault::read("error: x\n").said, json!({"error":"said","said":"error: x"}));
    assert_eq!(Fault::all(vec![one.clone(), one.clone()]), one);
    let both = Fault::all(vec![one.clone(), "b".into()]);
    assert_eq!(both.said, json!({"error":"several","errors":[one.said, {"error":"b"}]}));
}
