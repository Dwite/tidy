//! `tidy mcp --demo` and `tidy approve --demo` end to end (plan PR 13, CLI half).
//!
//! The model side is a real child process: the `tidy` binary, spoken to over its stdio as an MCP
//! client does (newline-delimited JSON-RPC). The human side is the CLI's `run` in this process,
//! with the test terminal and a paused clock, on the same `--root`: the two share nothing but
//! the files under it, as two processes do. The Demo phone is the oracle for "was it written".
//!
//! Unix only: the backup store is (tidy ships on macOS).
#![cfg(unix)]
// The JSON a test builds goes straight into the call.
#![allow(clippy::needless_pass_by_value)]

mod common;

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use common::{Scratch, Script, tidy, tidy_on, tidy_with};
use serde_json::{Value, json};

/// How long a reply from the child may take before the test gives up.
const WAIT: Duration = Duration::from_secs(60);

/// An MCP client over a child's stdio.
struct Client {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    next: u64,
}

impl Client {
    /// Start `tidy mcp --demo --root <root>`.
    fn start(root: &Path) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_tidy"))
            .args(["mcp", "--demo", "--root"])
            .arg(root)
            .env_remove("TIDY_HOME")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("the tidy binary runs");
        let stdin = child.stdin.take();
        let out = child.stdout.take().expect("piped stdout");
        let (tx, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(out).lines() {
                let Ok(line) = line else { break };
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let mut client = Self {
            child,
            stdin,
            lines,
            next: 0,
        };
        let init = client.request(
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "tidy-test", "version": "0"},
            }),
        );
        assert_eq!(init["serverInfo"]["name"], "tidy", "{init}");
        client.notify("notifications/initialized");
        client
    }

    fn send(&mut self, message: &Value) {
        let stdin = self.stdin.as_mut().expect("stdin is open");
        writeln!(stdin, "{message}").expect("the child reads");
        stdin.flush().expect("flush");
    }

    fn notify(&mut self, method: &str) {
        self.send(&json!({"jsonrpc": "2.0", "method": method}));
    }

    /// One request and its `result`. Anything the server sends first that is not this answer
    /// is skipped.
    fn request(&mut self, method: &str, params: Value) -> Value {
        self.next += 1;
        let id = self.next;
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        loop {
            let line = self
                .lines
                .recv_timeout(WAIT)
                .expect("the server answers in time");
            let message: Value = serde_json::from_str(&line).expect("a JSON-RPC line");
            if message["id"] == json!(id) {
                assert!(message.get("error").is_none(), "{method}: {message}");
                return message["result"].clone();
            }
        }
    }

    /// Call a tool. `(isError, structured content)`.
    fn call(&mut self, name: &str, args: Value) -> (bool, Value) {
        let result = self.request("tools/call", json!({"name": name, "arguments": args}));
        (
            result["isError"] == json!(true),
            result["structuredContent"].clone(),
        )
    }

    /// A tool call that must succeed.
    fn ok(&mut self, name: &str, args: Value) -> Value {
        let (is_error, content) = self.call(name, args);
        assert!(!is_error, "{name} failed: {content}");
        content
    }

    fn state(&mut self, request: &str) -> Value {
        self.ok("request_status", json!({"request": request}))["state"].clone()
    }

    /// Read the layout and ask for the last item of page 1 to go first on its page. `(request id,
    /// the item)`.
    fn request_move(&mut self) -> (String, String) {
        self.request_move_of(1)
    }

    /// Read the layout and ask for the `back`-th item of page 1, counted from its end, to go
    /// first on its page. `(request id, the item)`.
    fn request_move_of(&mut self, back: usize) -> (String, String) {
        let layout = self.ok("read_layout", json!({}));
        let page = &layout["pages"][0];
        let items = page["items"].as_array().expect("items");
        let item = items[items.len() - back]["id"]
            .as_str()
            .expect("an id")
            .to_owned();
        assert_ne!(items[0]["id"], json!(item), "the item is not first yet");
        let proposal = self.ok(
            "propose",
            json!({"base": layout["base"], "ops": [
                {"op": "move", "item": item, "to": {"at": "page", "page": page["page"], "position": 1}}
            ]}),
        );
        let proposal = proposal["proposal"].as_str().expect("an id").to_owned();
        let requested = self.ok("request_apply", json!({"proposal": proposal}));
        assert_eq!(requested["state"], json!({"state": "pending"}));
        (
            requested["request"].as_str().expect("an id").to_owned(),
            item,
        )
    }

    /// The ids on page 1 as the model reads them now.
    fn first_page(&mut self) -> Vec<String> {
        let layout = self.ok("read_layout", json!({}));
        layout["pages"][0]["items"]
            .as_array()
            .expect("items")
            .iter()
            .map(|i| i["id"].as_str().expect("an id").to_owned())
            .collect()
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        drop(self.stdin.take());
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// What the Demo phone shows, as `tidy demo read` prints it.
fn phone(root: &Path) -> String {
    let read = tidy(root, &["demo", "read"], &[]);
    assert_eq!(read.code, 0, "{}", read.err);
    read.out
}

#[test]
fn a_model_asks_over_mcp_a_person_approves_and_the_demo_phone_shows_it() {
    let root = Scratch::new("mcp-e2e");
    let root = root.path();
    let seed = phone(root);
    let mut model = Client::start(root);

    // The server lists exactly the model's tools, and none that approves or sends.
    let listed = model.request("tools/list", json!({}));
    let mut names: Vec<&str> = listed["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .map(|t| t["name"].as_str().expect("a name"))
        .collect();
    let mut table: Vec<&str> = tidy_engine::ModelTools::<tidy_cli::phone::SimPhone>::specs()
        .iter()
        .map(|t| t.name)
        .collect();
    names.sort_unstable();
    table.sort_unstable();
    assert_eq!(names, table, "{listed}");
    assert!(
        names
            .iter()
            .all(|n| !n.contains("approve") && !n.contains("deny")),
        "{names:?}"
    );

    // The model reads, plans, and asks. Nothing reaches the phone.
    let (request, item) = model.request_move();
    assert_eq!(model.state(&request), json!({"state": "pending"}));
    assert_eq!(phone(root), seed, "filing a request wrote");
    let steps = tidy(root, &["demo"], &[]);
    assert!(steps.out.contains("0 step(s)"), "{}", steps.out);

    // The person lists what waits: tidy's own lines for it.
    let listed = tidy(root, &["demo", "approve"], &[]);
    assert_eq!(listed.code, 0, "{}", listed.err);
    assert!(listed.out.contains(&request), "{}", listed.out);
    assert!(listed.out.contains("1 change(s)"), "{}", listed.out);
    assert!(listed.asked.is_empty(), "listing asks nothing");

    // A pipe cannot approve, and it leaves the request waiting.
    let piped = tidy_with(root, &["demo", "approve", &request], Script::pipe());
    assert_eq!(piped.code, 1, "{}", piped.out);
    assert!(piped.err.contains("needs a terminal"), "{}", piped.err);
    assert_eq!(model.state(&request), json!({"state": "pending"}));
    assert_eq!(phone(root), seed);

    // The person types the phrase. The write runs through the engine.
    let approved = tidy(root, &["demo", "approve", &request], &["apply 1"]);
    assert_eq!(approved.code, 0, "{}\n{}", approved.out, approved.err);
    assert_eq!(approved.asked.len(), 1);
    assert!(
        approved.asked[0].contains("`apply 1`"),
        "{:?}",
        approved.asked
    );
    assert!(approved.out.contains("tidy will change the Home Screen"));
    assert!(approved.out.contains("Done."), "{}", approved.out);

    // The Demo phone shows the move, to the person and to the model that waited in its process.
    let after = phone(root);
    assert_ne!(after, seed);
    assert_eq!(
        model.state(&request),
        json!({"state": "done", "outcome": "verified"})
    );
    assert_eq!(model.first_page()[0], item, "the model's next read");
    let none = tidy(root, &["demo", "approve"], &[]);
    assert!(none.out.contains("No request waits"), "{}", none.out);

    // A request that was decided cannot be decided again.
    let again = tidy(root, &["demo", "approve", &request], &["apply 1"]);
    assert_eq!(again.code, 1);
    assert_eq!(phone(root), after);
}

#[test]
fn a_person_who_says_no_denies_and_the_model_sees_it() {
    let root = Scratch::new("mcp-deny");
    let root = root.path();
    let seed = phone(root);
    let mut model = Client::start(root);
    let (request, _) = model.request_move();

    let denied = tidy(root, &["demo", "approve", &request], &["no"]);
    assert_eq!(denied.code, 1, "{}", denied.out);
    assert!(denied.err.contains("Cancelled"), "{}", denied.err);
    assert_eq!(model.state(&request), json!({"state": "denied"}));
    assert_eq!(phone(root), seed, "a denied request wrote");

    // The model may ask again, and a person may then say yes.
    let (second, item) = model.request_move();
    assert_ne!(second, request);
    let ok = tidy(root, &["demo", "approve", &second], &["apply 1"]);
    assert_eq!(ok.code, 0, "{}\n{}", ok.out, ok.err);
    assert_eq!(model.first_page()[0], item);
}

#[test]
fn approve_on_a_real_phone_refuses_before_it_opens_one() {
    let root = Scratch::new("mcp-real");
    for args in [&["approve"][..], &["approve", "r-0000000000000001"]] {
        let ran = tidy_with(root.path(), args, Script::person(&["apply 1"]));
        assert_eq!(ran.code, 1, "{args:?}: {}", ran.out);
        assert!(
            ran.err.contains("cannot write to a real phone"),
            "{}",
            ran.err
        );
        assert_eq!(ran.asked.len(), 0);
        assert_eq!(ran.out, "");
    }
}

#[test]
fn an_unknown_request_is_refused_and_nothing_is_written() {
    let root = Scratch::new("mcp-unknown");
    let root = root.path();
    let seed = phone(root);
    let ran = tidy(
        root,
        &["demo", "approve", "r-0000000000000001"],
        &["apply 1"],
    );
    assert_eq!(ran.code, 1, "{}", ran.out);
    assert!(ran.err.contains("Nothing was written"), "{}", ran.err);
    assert!(ran.asked.is_empty(), "nothing to ask about");
    assert_eq!(phone(root), seed);
}

#[test]
fn the_mcp_server_speaks_only_mcp_on_stdout_and_stops_when_the_client_leaves() {
    let root = Scratch::new("mcp-exit");
    let mut model = Client::start(root.path());
    // Closing stdin is how a client leaves: the server ends, with success.
    drop(model.stdin.take());
    let status = model.child.wait().expect("the child ends");
    assert!(status.success(), "{status:?}");
    // Every line it printed was JSON-RPC.
    while let Ok(line) = model.lines.try_recv() {
        let v: Value = serde_json::from_str(&line).expect("only JSON on stdout");
        assert_eq!(v["jsonrpc"], "2.0");
    }
}

/// A person deciding `first` who, while tidy waits for them to type, lets another terminal
/// approve `second` to its end; then they type the phrase for `first`.
struct Interleaved {
    root: PathBuf,
    second: String,
    other: Option<common::Ran>,
}

impl tidy_cli::Terminal for Interleaved {
    fn is_interactive(&self) -> bool {
        true
    }

    fn ask(&mut self, _: &str) -> std::io::Result<String> {
        let (root, second) = (self.root.clone(), self.second.clone());
        // Another process: its own runtime, its own Demo phone, the same files.
        let other =
            std::thread::spawn(move || tidy(&root, &["demo", "approve", &second], &["apply 1"]))
                .join()
                .expect("the other approve ends");
        self.other = Some(other);
        Ok("apply 1".to_owned())
    }
}

#[test]
fn a_request_decided_after_another_write_is_refused_and_that_write_stays() {
    let root = Scratch::new("mcp-race");
    let root = root.path();
    let mut model = Client::start(root);
    // Two requests on the same phone state, each moving another item.
    let (first, first_item) = model.request_move_of(1);
    let (second, second_item) = model.request_move_of(2);
    assert_ne!(first_item, second_item);

    let mut person = Interleaved {
        root: root.to_owned(),
        second: second.clone(),
        other: None,
    };
    let decided = tidy_on(root, &["demo", "approve", &first], &mut person);
    let other = person.other.expect("the other terminal ran");

    // The other terminal wrote `second`.
    assert_eq!(other.code, 0, "{}\n{}", other.out, other.err);
    assert!(other.out.contains("Done."), "{}", other.out);
    assert_eq!(
        model.state(&second),
        json!({"state": "done", "outcome": "verified"})
    );
    // `first` was planned on the state before it: it is not written over it.
    assert_eq!(decided.code, 1, "{}\n{}", decided.out, decided.err);
    assert!(!decided.out.contains("Done."), "{}", decided.out);
    assert_ne!(
        model.state(&first),
        json!({"state": "done", "outcome": "verified"})
    );
    // The phone holds `second`'s write, once, and nothing of `first`.
    let steps = tidy(root, &["demo"], &[]);
    assert!(steps.out.contains("1 step(s)"), "{}", steps.out);
    let page = model.first_page();
    assert_eq!(page[0], second_item, "{page:?}");
}

#[test]
fn mcp_on_a_real_phone_refuses_before_it_opens_anything() {
    let root = Scratch::new("mcp-real-server");
    let ran = tidy_with(root.path(), &["mcp"], Script::pipe());
    assert_eq!(ran.code, 1, "{}", ran.out);
    assert!(
        ran.err.contains("serves only the Demo phone"),
        "{}",
        ran.err
    );
    assert_eq!(ran.out, "", "stdout stays free of anything but MCP");
    let left: Vec<_> = std::fs::read_dir(root.path()).expect("the root").collect();
    assert!(left.is_empty(), "nothing was opened: {left:?}");
}
