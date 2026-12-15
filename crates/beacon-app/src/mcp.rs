//! `beacon mcp`: a Model Context Protocol server on standard input and
//! output, so an agent can work the panes of the session daemon: see
//! what is running, read a pane's text, type into it, start and end
//! shells, and wait for a command to finish.
//!
//! The protocol is JSON-RPC 2.0, one message a line. Only what a tool
//! server needs is implemented: initialize, ping, tools/list, tools/call.

use beacon_mux::{Client, Launch};
use beacon_vt::Status;
use serde_json::{Value, json};
use std::io::{self, BufRead, ErrorKind, Write};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Protocol revisions this server can speak, newest first.
const VERSIONS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];
/// Lines of a pane returned when the caller does not say how many.
const DEFAULT_LINES: u64 = 100;
/// The longest a single wait may last, in seconds.
const MAX_WAIT: f64 = 600.0;
/// How many of a pane's last lines a wait for text looks through, each
/// time it looks.
const WAIT_LINES: u32 = 2000;

pub struct Server {
    pipe: String,
    /// How to start the daemon when a shell is asked for and none runs.
    launch: Option<Launch>,
    /// The command a new pane runs when none is given.
    shell: String,
    /// The command a new agent runs.
    agent: String,
    client: Option<Client>,
}

fn tools() -> Value {
    let pane = json!({ "type": "integer", "description": "Pane id, as list_panes gives it" });
    json!([
        {
            "name": "list_panes",
            "description": "List the terminal panes Beacon is running: id, size, title, status, and for an agent's pane its name and worktree. Status is \"idle\" (at rest), \"busy\" (a command is running or output is arriving) or \"waiting\" (the program rang the bell or sent a notification and has had no input since).",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "list_sessions",
            "description": "List Beacon's sessions. A session is a named set of panes that a window shows as tabs; it keeps running when no window shows it. Each has a name, a count of panes, a count of windows showing it, and the most pressing status among its panes.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "read_pane",
            "description": "Read the text of a pane: its scrollback and screen, as plain text. Returns the last `lines` lines (100 unless given).",
            "inputSchema": { "type": "object", "properties": { "pane": pane, "lines": { "type": "integer", "minimum": 1, "description": "How many lines from the end to return" } }, "required": ["pane"] }
        },
        {
            "name": "send_input",
            "description": "Type text into a pane, exactly as given. Set `enter` to press Enter afterwards, which is what runs a command at a shell prompt. The text goes to whatever program has the pane, so read the pane first if unsure what that is.",
            "inputSchema": { "type": "object", "properties": { "pane": pane, "text": { "type": "string" }, "enter": { "type": "boolean", "description": "Press Enter after the text. Default false" } }, "required": ["pane", "text"] }
        },
        {
            "name": "spawn_pane",
            "description": "Start a new shell in a new pane and return its id. A Beacon window on its session shows it as a new tab. `command` is the command line to run instead of the user's default shell. `session` names the session it joins, made if there is none by that name; without it, the session of the newest window.",
            "inputSchema": { "type": "object", "properties": { "command": { "type": "string" }, "session": { "type": "string" } } }
        },
        {
            "name": "start_agent",
            "description": "Start another coding agent on a task of its own. It gets a new branch `agent/<name>` checked out as a separate git worktree beside the repository, and a pane running the agent there, so it cannot disturb other checkouts. Returns the pane id, branch and worktree path; give it its task with send_input and follow it with wait_for. Starting a name again reuses its worktree. The worktree and branch are kept when the pane ends.",
            "inputSchema": { "type": "object", "properties": { "name": { "type": "string", "description": "Short name: letters, digits, '-', '_' and '.'" }, "repo": { "type": "string", "description": "A directory inside the repository. Default: this server's working directory" }, "base": { "type": "string", "description": "Branch or commit to start from. Default: HEAD" } }, "required": ["name"] }
        },
        {
            "name": "kill_pane",
            "description": "End a pane's shell and everything running in it. The pane disappears.",
            "inputSchema": { "type": "object", "properties": { "pane": pane }, "required": ["pane"] }
        },
        {
            "name": "wait_for",
            "description": "Wait until a pane shows `text` in its last 2000 lines, or, when no text is given, until it is no longer busy. Returns the pane's status and its last lines. Fails if that takes longer than `timeout_seconds` (30 unless given, at most 600).",
            "inputSchema": { "type": "object", "properties": { "pane": pane, "text": { "type": "string" }, "timeout_seconds": { "type": "number", "minimum": 0 }, "lines": { "type": "integer", "minimum": 1, "description": "How many lines from the end to return (20 unless given)" } }, "required": ["pane"] }
        }
    ])
}

/// The last `n` lines of `text` that are not trailing blank lines.
pub fn tail(text: &str, n: usize) -> String {
    let lines: Vec<&str> = text.trim_end().lines().collect();
    lines[lines.len().saturating_sub(n)..].join("\n")
}

fn bad(message: impl Into<String>) -> io::Error {
    io::Error::new(ErrorKind::InvalidInput, message.into())
}

/// How long to wait when asked for `seconds`: 30 when nothing was said
/// or it was no number, no less than nothing, and no more than `most`.
pub fn wait_limit(seconds: Option<f64>, most: f64) -> Duration {
    Duration::from_secs_f64(seconds.filter(|s| !s.is_nan()).unwrap_or(30.0).clamp(0.0, most))
}

/// What a pane is doing; fails if there is no such pane. Asks for the
/// list, which is small, and not for the pane's text.
pub fn status_of(client: &mut Client, pane: u64) -> io::Result<Status> {
    client.list()?.into_iter().find(|p| p.id == pane).map(|p| p.status).ok_or_else(|| io::Error::other(format!("there is no pane {pane}")))
}

/// How a wait ended.
pub struct Waited {
    /// Whether what was waited for came; if not, time ran out.
    pub done: bool,
    pub status: Status,
    /// The pane's last lines, as many as were asked for.
    pub text: String,
}

/// Wait up to `limit` until `pane` shows `needle` in its last lines or,
/// with no needle, until it is not busy. `lines` is how many of its last
/// lines to give back. Fails if the pane is not there, or goes.
pub fn wait_for(client: &mut Client, pane: u64, needle: Option<&str>, limit: Duration, lines: usize) -> io::Result<Waited> {
    let deadline = Instant::now() + limit;
    let lines = lines.min(u32::MAX as usize);
    loop {
        let status = status_of(client, pane)?;
        // Only a wait for text reads any, and then only the end of it.
        let (done, shown) = match needle {
            Some(needle) => {
                let text = client.read_tail(pane, WAIT_LINES.max(lines as u32))?;
                (text.contains(needle), Some(text))
            }
            None => (status != Status::Busy, None),
        };
        if done || Instant::now() >= deadline {
            let text = match shown {
                Some(text) => tail(&text, lines),
                None if lines == 0 => String::new(),
                None => client.read_tail(pane, lines as u32)?,
            };
            return Ok(Waited { done, status, text });
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

impl Server {
    pub fn new(pipe: String, launch: Option<Launch>, shell: String, agent: String) -> Self {
        Server { pipe, launch, shell, agent, client: None }
    }

    /// The connection to the daemon, made when first needed. Only
    /// starting a shell may start the daemon.
    fn client(&mut self, may_start: bool) -> io::Result<&mut Client> {
        if self.client.is_none() {
            let launch = if may_start { self.launch.clone() } else { None };
            let client = Client::connect(&self.pipe, launch, Arc::new(|| {})).map_err(|e| match e.kind() {
                ErrorKind::NotFound => io::Error::new(ErrorKind::NotFound, "Beacon's session daemon is not running, so there are no panes. spawn_pane starts it."),
                _ => e,
            })?;
            self.client = Some(client);
        }
        Ok(self.client.as_mut().expect("just set"))
    }

    fn call(&mut self, name: &str, args: &Value) -> io::Result<String> {
        let pane = || args.get("pane").and_then(Value::as_u64).ok_or_else(|| bad("\"pane\" must be a pane id (a whole number)"));
        let lines = |default: u64| args.get("lines").and_then(Value::as_u64).unwrap_or(default).max(1) as usize;
        match name {
            "list_panes" => {
                let panes = self.client(false)?.list()?;
                let items: Vec<Value> = panes.iter().map(|p| json!({ "id": p.id, "cols": p.cols, "rows": p.rows, "status": p.status.name(), "title": p.title, "agent": p.label, "cwd": p.cwd, "session": p.session })).collect();
                Ok(Value::Array(items).to_string())
            }
            "list_sessions" => {
                let sessions = self.client(false)?.sessions()?;
                let items: Vec<Value> = sessions.iter().map(|s| json!({ "name": s.name, "panes": s.panes, "windows": s.windows, "status": s.status.name() })).collect();
                Ok(Value::Array(items).to_string())
            }
            "read_pane" => Ok(self.client(false)?.read_tail(pane()?, lines(DEFAULT_LINES).min(u32::MAX as usize) as u32)?),
            "send_input" => {
                let pane = pane()?;
                let mut text = args.get("text").and_then(Value::as_str).ok_or_else(|| bad("\"text\" must be a string"))?.to_string();
                if args.get("enter").and_then(Value::as_bool).unwrap_or(false) {
                    text.push('\r');
                }
                let client = self.client(false)?;
                status_of(client, pane)?; // fails if there is no such pane
                client.input(pane, text.as_bytes());
                client.list()?; // an answer after the input proves it was taken
                Ok(format!("sent to pane {pane}"))
            }
            "spawn_pane" => {
                let command = args.get("command").and_then(Value::as_str).filter(|c| !c.trim().is_empty()).unwrap_or(&self.shell).to_string();
                let session = args.get("session").and_then(Value::as_str).unwrap_or_default().to_string();
                let pane = self.client(true)?.spawn_wait_to(&command, 120, 30, "", "", &session)?;
                Ok(json!({ "pane": pane }).to_string())
            }
            "start_agent" => {
                let name = args.get("name").and_then(Value::as_str).ok_or_else(|| bad("\"name\" must be a string"))?;
                let dir = args.get("repo").and_then(Value::as_str).map(std::path::PathBuf::from).or_else(|| std::env::current_dir().ok()).unwrap_or_default();
                let base = args.get("base").and_then(Value::as_str).filter(|b| !b.is_empty());
                let (pane, at, made) = crate::agent::start(&self.pipe, &dir, name, base, &self.agent).map_err(io::Error::other)?;
                Ok(json!({ "pane": pane, "branch": at.branch, "worktree": at.path, "created": made }).to_string())
            }
            "kill_pane" => {
                let pane = pane()?;
                let client = self.client(false)?;
                status_of(client, pane)?;
                client.kill(pane);
                client.list()?;
                Ok(format!("ended pane {pane}"))
            }
            "wait_for" => {
                let pane = pane()?;
                let needle = args.get("text").and_then(Value::as_str).filter(|t| !t.is_empty());
                let limit = wait_limit(args.get("timeout_seconds").and_then(Value::as_f64), MAX_WAIT);
                let waited = wait_for(self.client(false)?, pane, needle, limit, lines(20))?;
                if !waited.done {
                    let what = needle.map_or("was still busy".to_string(), |n| format!("did not show {n:?}"));
                    return Err(io::Error::new(ErrorKind::TimedOut, format!("pane {pane} {what} after {} seconds. Its last lines:\n\n{}", limit.as_secs_f64(), waited.text)));
                }
                Ok(format!("status: {}\n\n{}", waited.status.name(), waited.text))
            }
            other => Err(bad(format!("there is no tool named \"{other}\""))),
        }
    }

    /// Answer one message. Notifications get no answer.
    pub fn handle(&mut self, message: &Value) -> Option<Value> {
        let id = message.get("id").filter(|id| !id.is_null()).cloned();
        let method = message.get("method").and_then(Value::as_str);
        let params = message.get("params").cloned().unwrap_or(Value::Null);
        let result = match method {
            Some("initialize") => {
                let asked = params.get("protocolVersion").and_then(Value::as_str).unwrap_or("");
                let version = VERSIONS.iter().find(|v| **v == asked).unwrap_or(&VERSIONS[0]);
                Ok(json!({
                    "protocolVersion": version,
                    "capabilities": { "tools": {} },
                    "serverInfo": { "name": "beacon", "title": "Beacon terminal", "version": env!("CARGO_PKG_VERSION") },
                    "instructions": "Tools for the terminal panes of the Beacon terminal. Panes hold the user's own shells: read a pane before typing into it, and do not end panes you did not start unless asked."
                }))
            }
            Some("ping") => Ok(json!({})),
            Some("tools/list") => Ok(json!({ "tools": tools() })),
            Some("tools/call") => {
                let name = params.get("name").and_then(Value::as_str).unwrap_or("");
                let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
                let outcome = self.call(name, &args);
                if outcome.as_ref().is_err_and(|e| matches!(e.kind(), ErrorKind::BrokenPipe | ErrorKind::TimedOut) && !e.to_string().starts_with("pane ")) {
                    self.client = None; // the daemon went away: connect afresh next time
                }
                // A tool that fails is still an answer; the caller reads why.
                Ok(match outcome {
                    Ok(text) => json!({ "content": [{ "type": "text", "text": text }], "isError": false }),
                    Err(e) => json!({ "content": [{ "type": "text", "text": e.to_string() }], "isError": true }),
                })
            }
            Some(other) => Err((-32601, format!("method not found: {other}"))),
            None => Err((-32600, "not a request".to_string())),
        };
        let id = id?; // a notification: nothing to send back
        Some(match result {
            Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
            Err((code, message)) => json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } }),
        })
    }

    /// Serve until the input ends.
    pub fn serve(&mut self, input: impl BufRead, mut output: impl Write) -> io::Result<()> {
        for line in input.lines() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            let answer = match serde_json::from_str::<Value>(&line) {
                Ok(message) => self.handle(&message),
                Err(e) => Some(json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32700, "message": format!("not JSON: {e}") } })),
            };
            if let Some(answer) = answer {
                writeln!(output, "{answer}")?;
                output.flush()?;
            }
        }
        Ok(())
    }
}

/// Run `beacon mcp`; `args` are the words after `mcp`. Returns the exit code.
pub fn run(args: &[String], shell: &str, agent: &str) -> i32 {
    let pipe = args.iter().position(|a| a == "--pipe").and_then(|i| args.get(i + 1)).cloned().unwrap_or_else(beacon_mux::default_pipe);
    let launch = std::env::current_exe().ok().map(|program| Launch { program, args: vec!["--daemon".into(), "--pipe".into(), pipe.clone()] });
    let mut server = Server::new(pipe, launch, shell.to_string(), agent.to_string());
    match server.serve(io::stdin().lock(), io::stdout().lock()) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("beacon mcp: {e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text_of(answer: &Value) -> (&str, bool) {
        let result = &answer["result"];
        (result["content"][0]["text"].as_str().unwrap(), result["isError"].as_bool().unwrap())
    }

    #[test]
    fn tail_keeps_the_last_lines_and_drops_trailing_blanks() {
        assert_eq!(tail("a\nb\nc\n\n\n", 2), "b\nc");
        assert_eq!(tail("a\nb", 10), "a\nb");
        assert_eq!(tail("", 3), "");
        assert_eq!(tail("a\n\nb\n", 2), "\nb");
    }

    #[test]
    fn a_wait_is_as_long_as_asked_within_reason() {
        assert_eq!(wait_limit(None, MAX_WAIT), Duration::from_secs(30));
        assert_eq!(wait_limit(Some(2.5), MAX_WAIT), Duration::from_millis(2500));
        for (asked, given) in [(-1.0, 0.0), (f64::NEG_INFINITY, 0.0), (f64::INFINITY, MAX_WAIT), (1e30, MAX_WAIT), (f64::NAN, 30.0)] {
            assert_eq!(wait_limit(Some(asked), MAX_WAIT), Duration::from_secs_f64(given), "{asked}");
        }
    }

    #[test]
    fn the_protocol_is_answered_without_a_daemon() {
        let mut s = Server::new(crate::testing::pipe("mcp-none"), None, "cmd.exe".into(), "cmd.exe".into());
        let hello = s.handle(&json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-03-26", "capabilities": {} } })).unwrap();
        assert_eq!(hello["result"]["protocolVersion"], "2025-03-26", "the caller's revision when known");
        assert_eq!(hello["result"]["serverInfo"]["name"], "beacon");
        let newer = s.handle(&json!({ "jsonrpc": "2.0", "id": 2, "method": "initialize", "params": { "protocolVersion": "2099-01-01" } })).unwrap();
        assert_eq!(newer["result"]["protocolVersion"], VERSIONS[0], "otherwise the newest this server knows");
        assert!(s.handle(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })).is_none(), "notifications get no answer");
        assert_eq!(s.handle(&json!({ "jsonrpc": "2.0", "id": "p", "method": "ping" })).unwrap(), json!({ "jsonrpc": "2.0", "id": "p", "result": {} }));
        assert_eq!(s.handle(&json!({ "jsonrpc": "2.0", "id": 3, "method": "resources/list" })).unwrap()["error"]["code"], -32601);

        let listed = s.handle(&json!({ "jsonrpc": "2.0", "id": 4, "method": "tools/list" })).unwrap();
        let names: Vec<&str> = listed["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["list_panes", "list_sessions", "read_pane", "send_input", "spawn_pane", "start_agent", "kill_pane", "wait_for"]);
        for tool in listed["result"]["tools"].as_array().unwrap() {
            assert_eq!(tool["inputSchema"]["type"], "object", "{}", tool["name"]);
        }

        // With no daemon, a tool fails as a tool result that says why.
        let answer = s.handle(&json!({ "jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": { "name": "list_panes", "arguments": {} } })).unwrap();
        let (text, failed) = text_of(&answer);
        assert!(failed && text.contains("not running"), "{text}");
    }

    #[test]
    fn messages_are_served_a_line_at_a_time() {
        let mut s = Server::new(crate::testing::pipe("mcp-lines"), None, "cmd.exe".into(), "cmd.exe".into());
        let input = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n\n{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\nnot json\n";
        let mut out = Vec::new();
        s.serve(input.as_bytes(), &mut out).unwrap();
        let lines: Vec<Value> = String::from_utf8(out).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0]["id"], 1);
        assert_eq!(lines[1]["error"]["code"], -32700);
    }

    #[test]
    fn tools_work_a_real_daemon() {
        let pipe = crate::testing::pipe("mcp-test");
        let daemon = {
            let pipe = pipe.clone();
            std::thread::spawn(move || beacon_mux::daemon::run(&pipe))
        };
        let mut s = Server::new(pipe, None, crate::testing::SHELL.into(), "cmd.exe".into());
        let mut call = |name: &str, arguments: Value| {
            let answer = s.handle(&json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": name, "arguments": arguments } })).unwrap();
            let (text, failed) = text_of(&answer);
            (text.to_string(), failed)
        };
        // The daemon needs a moment to open its pipe.
        let deadline = Instant::now() + Duration::from_secs(10);
        let spawned = loop {
            let (text, failed) = call("spawn_pane", json!({}));
            if !failed {
                break text;
            }
            assert!(Instant::now() < deadline, "{text}");
            std::thread::sleep(Duration::from_millis(50));
        };
        let pane = serde_json::from_str::<Value>(&spawned).unwrap()["pane"].as_u64().unwrap();

        let (listed, failed) = call("list_panes", json!({}));
        assert!(!failed);
        let listed: Value = serde_json::from_str(&listed).unwrap();
        assert_eq!((listed[0]["id"].as_u64(), listed.as_array().unwrap().len()), (Some(pane), 1));
        assert!(listed[0]["status"].is_string());

        assert!(!call("send_input", json!({ "pane": pane, "text": crate::testing::SAY, "enter": true })).1);
        let (shown, failed) = call("wait_for", json!({ "pane": pane, "text": crate::testing::SAID, "timeout_seconds": 10 }));
        assert!(!failed && shown.starts_with("status: "), "{shown}");
        let (idle, failed) = call("wait_for", json!({ "pane": pane, "timeout_seconds": 10 }));
        assert!(!failed && idle.starts_with("status: idle"), "{idle}");
        let (text, failed) = call("read_pane", json!({ "pane": pane, "lines": 3 }));
        assert!(!failed && text.contains(crate::testing::SAID) && text.lines().count() <= 3, "{text}");

        // Mistakes come back as failed results the caller can read.
        let (text, failed) = call("wait_for", json!({ "pane": pane, "text": "never-shown", "timeout_seconds": 0.2 }));
        assert!(failed && text.contains("did not show"), "{text}");
        assert!(call("read_pane", json!({ "pane": pane + 50 })).1);
        for tool in ["send_input", "kill_pane", "wait_for"] {
            let (text, failed) = call(tool, json!({ "pane": pane + 50, "text": "x" }));
            assert!(failed && text.contains("no pane"), "{tool}: {text}");
        }
        let (text, failed) = call("wait_for", json!({ "pane": pane, "text": "never-shown", "timeout_seconds": -5 }));
        assert!(failed && text.contains("did not show"), "{text}");
        assert!(call("read_pane", json!({})).1, "pane is required");
        assert!(call("launch_rockets", json!({})).1);
        let (text, failed) = call("start_agent", json!({ "name": "not a name" }));
        assert!(failed && text.contains("may only have"), "{text}");

        assert!(!call("kill_pane", json!({ "pane": pane })).1);
        drop(s);
        daemon.join().unwrap().unwrap(); // no panes and no clients: the daemon ends
    }
}
