//! The `tidy` binary: the process's streams, terminal and clock around [`tidy_cli::run`].

use std::path::PathBuf;
use std::process::ExitCode;

use tidy_cli::{Env, Pace, StdTerminal};

/// Where tidy keeps its files when `--root` is not given: `$TIDY_HOME`, else the user's data
/// folder.
fn default_root() -> Option<PathBuf> {
    if let Some(home) = std::env::var_os("TIDY_HOME").filter(|h| !h.is_empty()) {
        return Some(PathBuf::from(home));
    }
    let home = PathBuf::from(std::env::var_os("HOME").filter(|h| !h.is_empty())?);
    if cfg!(target_os = "macos") {
        Some(home.join("Library/Application Support/tidy"))
    } else {
        Some(home.join(".local/share/tidy"))
    }
}

fn main() -> ExitCode {
    let mut out = std::io::stdout();
    let mut err = std::io::stderr();
    let mut terminal = StdTerminal;
    let code = tidy_cli::run(
        std::env::args().skip(1),
        Env {
            out: &mut out,
            err: &mut err,
            terminal: &mut terminal,
            pace: Pace::real(),
            default_root: default_root(),
        },
    );
    ExitCode::from(code)
}
