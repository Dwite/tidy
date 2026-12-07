//! A driver for the CLI in a test: its own streams, a scripted terminal and a paused clock.
#![allow(dead_code)] // each test file uses part of it

use std::io;
use std::path::{Path, PathBuf};

use tidy_cli::{Env, Pace, Terminal};

/// A terminal that answers from a script and records what it was asked.
pub struct Script {
    interactive: bool,
    answers: Vec<String>,
    pub asked: Vec<String>,
}

impl Script {
    pub fn person(answers: &[&str]) -> Self {
        Self {
            interactive: true,
            answers: answers.iter().rev().map(|a| (*a).to_owned()).collect(),
            asked: Vec::new(),
        }
    }

    pub fn pipe() -> Self {
        Self {
            interactive: false,
            answers: Vec::new(),
            asked: Vec::new(),
        }
    }
}

impl Terminal for Script {
    fn is_interactive(&self) -> bool {
        self.interactive
    }

    fn ask(&mut self, prompt: &str) -> io::Result<String> {
        self.asked.push(prompt.to_owned());
        Ok(self.answers.pop().unwrap_or_default())
    }
}

/// What one run printed and returned.
pub struct Ran {
    pub code: u8,
    pub out: String,
    pub err: String,
    pub asked: Vec<String>,
}

/// A paused clock: the settle window of a write takes no real time.
fn paused() -> Pace {
    Pace::with(|| {
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .start_paused(true)
            .build()
    })
}

/// Run `tidy <args>` with files under `root`, answering the terminal from `script`.
pub fn tidy_with(root: &Path, args: &[&str], mut script: Script) -> Ran {
    let mut ran = tidy_on(root, args, &mut script);
    ran.asked = script.asked;
    ran
}

/// Run `tidy <args>` with files under `root` on `terminal`. `asked` is left empty.
pub fn tidy_on(root: &Path, args: &[&str], terminal: &mut dyn Terminal) -> Ran {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = tidy_cli::run(
        args.iter()
            .copied()
            .chain(["--root", root.to_str().expect("a path")]),
        Env {
            out: &mut out,
            err: &mut err,
            terminal,
            pace: paused(),
            default_root: None,
        },
    );
    Ran {
        code,
        out: String::from_utf8(out).expect("UTF-8 output"),
        err: String::from_utf8(err).expect("UTF-8 errors"),
        asked: Vec::new(),
    }
}

/// Run `tidy <args>` where a person types `answers`.
pub fn tidy(root: &Path, args: &[&str], answers: &[&str]) -> Ran {
    tidy_with(root, args, Script::person(answers))
}

/// A scratch directory that goes away with the value.
pub struct Scratch(pub PathBuf);

impl Scratch {
    pub fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("tidy-cli-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("a scratch dir");
        Self(dir)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The golden layout file for the Demo phone.
pub fn golden() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/layout.toml")
}
