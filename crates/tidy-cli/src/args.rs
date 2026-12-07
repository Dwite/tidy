//! The command line: a [`Cli`] with global options and one [`Command`].
//!
//! The parser is small and has no dependency. `Command` is an enum so that a subcommand is one
//! more variant and one more arm of the command parser.

use std::path::PathBuf;

/// How `tidy read` prints the layout.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Format {
    #[default]
    Text,
    Json,
    /// A layout file ([`crate::layout_file`]) to start from.
    Toml,
}

/// What `tidy demo` does when it is not followed by another command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DemoAction {
    /// Say what the Demo phone is and what it holds.
    Status,
    /// Forget everything done to the Demo phone: the next command starts from its seed.
    Reset,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    /// Print the phone's Home Screen.
    Read { format: Format },
    /// Show what a layout file would change. Writes nothing.
    Plan { file: PathBuf },
    /// Show what a layout file would change, ask, and write it.
    Apply { file: PathBuf, glitch: bool },
    /// List the backups tidy saved before its writes.
    Backups,
    /// Restore an open Restore offer: what recovery keeps after a write that ended in a state
    /// tidy did not write.
    Restore { apply: Option<String> },
    /// Serve the model-side tools over MCP on stdin and stdout. Writes nothing. Demo phone only.
    Mcp,
    /// List the requests a model filed, or decide one on the terminal.
    Approve { request: Option<String> },
    /// The Demo phone itself.
    Demo(DemoAction),
}

/// The whole command line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cli {
    /// Use the simulated Demo phone, not a real one.
    pub demo: bool,
    pub root: Option<PathBuf>,
    pub udid: Option<String>,
    pub command: Command,
}

/// What a parse found that is not a command to run.
#[derive(Debug, PartialEq, Eq)]
pub enum Parsed {
    Run(Box<Cli>),
    Help,
    Version,
}

/// A command line that does not parse. The text says what to fix.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct UsageError(pub String);

fn usage(text: impl Into<String>) -> UsageError {
    UsageError(text.into())
}

pub const USAGE: &str = "\
tidy: arrange an iPhone Home Screen from a Mac.

usage: tidy [options] <command>

commands:
  read [--format text|json|toml]   print the Home Screen (toml gives a layout file to start from)
  plan <layout.toml>               show what the file would change; writes nothing
  apply <layout.toml>              show the changes, ask on the terminal, then write them
  backups                          list the backups tidy saved before each write
  restore [<apply-id>]             undo a write that ended in a state tidy did not write
  mcp                              serve the model-side tools over MCP on stdin and stdout; a model
                                   can read and ask, never write (Demo phone only: --demo)
  approve [<request>]              list what a model asked for, or decide one on the terminal
  demo [reset | <command>]         the simulated Demo phone; `tidy demo read` is `tidy --demo read`

options:
  --demo           use the simulated Demo phone, not a real one
  --root <dir>     where tidy keeps its files (default: $TIDY_HOME, else the user data folder)
  --udid <id>      pick a phone when several are plugged in
  --glitch         with `apply --demo`: the Demo phone changes by itself right after the write,
                   so the write ends in a state tidy did not write, and `restore` has an offer
  -h, --help       print this text
  -V, --version    print the version

tidy writes only to the Demo phone in this version. On a real phone it reads; `mcp` and
`approve` work on the Demo phone only.

A model asks through `tidy mcp`; a person decides in another terminal with `tidy approve`. Both
use one queue in the tidy folder, so give both the same --root (or the same $TIDY_HOME).
";

impl Command {
    fn parse(words: &[String], glitch: bool, format: Option<Format>) -> Result<Self, UsageError> {
        let name = words
            .first()
            .ok_or_else(|| usage("no command; try `tidy --help`"))?;
        let rest = &words[1..];
        let one_file = |what: &str| match rest {
            [file] => Ok(PathBuf::from(file)),
            _ => Err(usage(format!("`tidy {what}` takes one layout file"))),
        };
        let none = |what: &str| {
            if rest.is_empty() {
                Ok(())
            } else {
                Err(usage(format!("`tidy {what}` takes no arguments")))
            }
        };
        if format.is_some() && name != "read" {
            return Err(usage("--format is for `tidy read`"));
        }
        if glitch && name != "apply" {
            return Err(usage("--glitch is for `tidy apply --demo`"));
        }
        match name.as_str() {
            "read" => {
                none("read")?;
                Ok(Self::Read {
                    format: format.unwrap_or_default(),
                })
            }
            "plan" => Ok(Self::Plan {
                file: one_file("plan")?,
            }),
            "apply" => Ok(Self::Apply {
                file: one_file("apply")?,
                glitch,
            }),
            "backups" => {
                none("backups")?;
                Ok(Self::Backups)
            }
            "restore" => match rest {
                [] => Ok(Self::Restore { apply: None }),
                [id] => Ok(Self::Restore {
                    apply: Some(id.clone()),
                }),
                _ => Err(usage("`tidy restore` takes at most one apply id")),
            },
            "mcp" => {
                none("mcp")?;
                Ok(Self::Mcp)
            }
            "approve" => match rest {
                [] => Ok(Self::Approve { request: None }),
                [id] => Ok(Self::Approve {
                    request: Some(id.clone()),
                }),
                _ => Err(usage("`tidy approve` takes at most one request id")),
            },
            other => Err(usage(format!("no command `{other}`; try `tidy --help`"))),
        }
    }
}

/// Parse the arguments after the program name.
pub fn parse<I, S>(args: I) -> Result<Parsed, UsageError>
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    let mut demo = false;
    let mut root = None;
    let mut udid = None;
    let mut format = None;
    let mut glitch = false;
    let mut words: Vec<String> = Vec::new();
    let mut args = args.into_iter().map(Into::into);
    while let Some(arg) = args.next() {
        // `--name=value` and `--name value` are the same.
        let (flag, inline) = match arg.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f.to_owned(), Some(v.to_owned())),
            _ => (arg.clone(), None),
        };
        let mut value = |what: &str| {
            inline
                .clone()
                .or_else(|| args.next())
                .ok_or_else(|| usage(format!("{what} needs a value")))
        };
        match flag.as_str() {
            "-h" | "--help" => return Ok(Parsed::Help),
            "-V" | "--version" => return Ok(Parsed::Version),
            "--demo" => demo = true,
            "--glitch" => glitch = true,
            "--root" => root = Some(PathBuf::from(value("--root")?)),
            "--udid" => udid = Some(value("--udid")?),
            "--format" => {
                format = Some(match value("--format")?.as_str() {
                    "text" => Format::Text,
                    "json" => Format::Json,
                    "toml" => Format::Toml,
                    other => {
                        return Err(usage(format!(
                            "unknown format `{other}`: use text, json or toml"
                        )));
                    }
                });
            }
            f if f.starts_with('-') && f.len() > 1 => {
                return Err(usage(format!("unknown option `{f}`; try `tidy --help`")));
            }
            _ => words.push(arg),
        }
    }
    let command = if words.first().map(String::as_str) == Some("demo") {
        demo = true;
        match &words[1..] {
            [] if !glitch && format.is_none() => Command::Demo(DemoAction::Status),
            [x] if x == "reset" => Command::Demo(DemoAction::Reset),
            [] => return Err(usage("`tidy demo` takes a command, or `reset`")),
            rest => Command::parse(rest, glitch, format)?,
        }
    } else {
        Command::parse(&words, glitch, format)?
    };
    if glitch && !demo {
        return Err(usage("--glitch works only with --demo"));
    }
    Ok(Parsed::Run(Box::new(Cli {
        demo,
        root,
        udid,
        command,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(args: &[&str]) -> Result<Cli, UsageError> {
        match parse(args.iter().copied())? {
            Parsed::Run(c) => Ok(*c),
            other => panic!("not a command: {other:?}"),
        }
    }

    #[test]
    fn a_command_with_global_options_in_any_place() {
        let c = run(&["--demo", "plan", "layout.toml", "--root", "/x"]).unwrap();
        assert!(c.demo);
        assert_eq!(c.root, Some(PathBuf::from("/x")));
        assert_eq!(
            c.command,
            Command::Plan {
                file: PathBuf::from("layout.toml")
            }
        );
    }

    #[test]
    fn demo_alone_is_a_status_and_demo_then_a_command_runs_it_on_the_demo() {
        assert_eq!(
            run(&["demo"]).unwrap().command,
            Command::Demo(DemoAction::Status)
        );
        let c = run(&["demo", "read", "--format=toml"]).unwrap();
        assert!(c.demo);
        assert_eq!(
            c.command,
            Command::Read {
                format: Format::Toml
            }
        );
        assert_eq!(
            run(&["demo", "reset"]).unwrap().command,
            Command::Demo(DemoAction::Reset)
        );
    }

    #[test]
    fn a_bad_command_line_says_what_to_fix() {
        for (args, word) in [
            (&["frobnicate"][..], "frobnicate"),
            (&[][..], "no command"),
            (&["plan"][..], "one layout file"),
            (&["read", "--format", "xml"][..], "xml"),
            (&["read", "--bogus"][..], "--bogus"),
            (&["plan", "f", "--format", "toml"][..], "--format"),
            (&["apply", "f", "--glitch"][..], "--demo"),
            (&["--root"][..], "needs a value"),
        ] {
            let e = run(args).unwrap_err();
            assert!(e.0.contains(word), "{args:?}: {e}");
        }
    }

    #[test]
    fn mcp_and_approve_take_the_demo_flag_and_a_request() {
        let c = run(&["mcp", "--demo"]).unwrap();
        assert!(c.demo);
        assert_eq!(c.command, Command::Mcp);
        assert_eq!(
            run(&["approve"]).unwrap().command,
            Command::Approve { request: None }
        );
        let c = run(&["demo", "approve", "r-0000000000000001"]).unwrap();
        assert!(c.demo);
        assert_eq!(
            c.command,
            Command::Approve {
                request: Some("r-0000000000000001".to_owned())
            }
        );
        for (args, word) in [
            (&["mcp", "extra"][..], "no arguments"),
            (&["approve", "a", "b"][..], "at most one"),
        ] {
            assert!(run(args).unwrap_err().0.contains(word), "{args:?}");
        }
    }

    #[test]
    fn help_and_version_are_not_commands() {
        assert_eq!(parse(["-h"]).unwrap(), Parsed::Help);
        assert_eq!(parse(["plan", "--version"]).unwrap(), Parsed::Version);
    }
}
