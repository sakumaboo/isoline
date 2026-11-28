//! `isoline mcp`: the CLI as an MCP server over stdin/stdout (#123,
//! docs/design/editor.md), for clients that speak MCP rather than run
//! commands.
//!
//! It is a thin adapter with no logic of its own: each tool *is* a command.
//! The tool list and every input schema are derived from the clap command
//! tree ([`crate::cli::Cli`]); a call is turned back into that command's
//! argument list, parsed by clap and run in-process through
//! [`crate::cli::run`] with its output captured ([`crate::out`]). The
//! result is the command's `--json` output; a non-zero exit is a tool error
//! that carries the isoline error code.
//!
//! The MCP side is the official Rust SDK, `rmcp`.

use std::sync::Arc;

use clap::{ArgAction, CommandFactory};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
    JsonObject, ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer, ServerHandler, ServiceExt};
use serde_json::{Map, Value, json};

use crate::cli::Cli;
use crate::install::BinaryWatch;
use crate::{EXIT_DIAGNOSTICS, EXIT_IO, EXIT_USAGE};

/// The commands served, by their path in the command tree. Left out:
/// `watch` (never returns), `ir` (prints IR/WGSL, no `--json`), `lsp`,
/// `mcp`, `init` and `edit` (start or set up things, not query or edit).
const COMMANDS: &[&str] = &["check", "build", "fmt", "nodes", "graph", "session"];

/// Arguments the adapter sets itself: the JSON output switch, and
/// `nodes --markdown` (a docs generator; not JSON).
const HIDDEN: &[&str] = &["json", "message_format", "markdown"];

/// The longest `session_events` wait, in seconds: shorter than the
/// editor's own 60 s cap, so a call answers well inside the request
/// timeouts MCP clients use.
pub const MAX_EVENTS_WAIT: f64 = 30.0;

/// One tool: a leaf of the command tree.
#[derive(Clone, Debug)]
pub struct ToolSpec {
    /// `graph_set`
    pub name: String,
    /// `["graph", "set"]`
    pub path: Vec<String>,
    pub description: String,
    pub args: Vec<ArgSpec>,
    /// `--json`, `--message-format json`: always passed.
    forced: Vec<String>,
}

/// One argument of a command, as a property of the tool's input.
#[derive(Clone, Debug)]
pub struct ArgSpec {
    /// The property name: an option's flag (`--dry-run` → `dry_run`), a
    /// positional's name.
    pub prop: String,
    id: String,
    long: Option<String>,
    positional: bool,
    shape: Shape,
    required: bool,
    schema: Value,
    /// Takes inline JSON (an array or object) as well as a string.
    json: bool,
}

/// The arguments that take inline JSON, by tool: `graph_apply`'s edits.
const JSON_ARGS: &[(&str, &str)] = &[("graph_apply", "edits")];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shape {
    /// `--flag`
    Flag,
    /// one value
    One,
    /// repeatable / several values
    Many,
}

/// Every tool, from the command tree.
pub fn tools() -> Vec<ToolSpec> {
    let root = Cli::command();
    let mut out = Vec::new();
    for c in root.get_subcommands() {
        if COMMANDS.contains(&c.get_name()) {
            collect(c, &mut vec![c.get_name().to_string()], &mut out);
        }
    }
    out
}

fn collect(c: &clap::Command, path: &mut Vec<String>, out: &mut Vec<ToolSpec>) {
    if c.has_subcommands() {
        for s in c.get_subcommands() {
            if s.get_name() == "help" {
                continue;
            }
            path.push(s.get_name().to_string());
            collect(s, path, out);
            path.pop();
        }
        return;
    }
    let mut args = Vec::new();
    let mut forced = Vec::new();
    for a in c.get_arguments() {
        let id = a.get_id().as_str();
        if id == "help" || id == "version" {
            continue;
        }
        if HIDDEN.contains(&id) {
            match id {
                "json" => forced.push("--json".to_string()),
                "message_format" => forced.extend(["--message-format".into(), "json".into()]),
                _ => {}
            }
            continue;
        }
        args.push(arg_spec(a));
    }
    // An option is named by its flag (`dry_run`, `as`, `param`), unless a
    // positional has that name (`fmt --paths`): then by its field
    // (`path_mode`).
    for i in 0..args.len() {
        if !args[i].positional && args.iter().any(|b| b.positional && b.prop == args[i].prop) {
            args[i].prop = args[i].id.clone();
        }
    }
    let about = c
        .get_about()
        .map(|s| s.to_string())
        .unwrap_or_default()
        .replace('\n', " ");
    let name = path.join("_").replace('-', "_");
    for a in &mut args {
        if JSON_ARGS.contains(&(name.as_str(), a.prop.as_str())) {
            a.json = true;
            let description = a.schema["description"].clone();
            a.schema = json!({
                "anyOf": [
                    {"type": "array", "items": {"type": "object"}},
                    {"type": "string"},
                ],
                "description": description,
            });
        }
    }
    let description = format!("`isoline {}`: {about}", path.join(" "));
    out.push(ToolSpec {
        name,
        path: path.clone(),
        description,
        args,
        forced,
    });
}

fn arg_spec(a: &clap::Arg) -> ArgSpec {
    use std::any::TypeId;
    let shape = match a.get_action() {
        ArgAction::SetTrue => Shape::Flag,
        ArgAction::Append => Shape::Many,
        _ if a.get_num_args().is_some_and(|r| r.max_values() > 1) => Shape::Many,
        _ => Shape::One,
    };
    let vp = a.get_value_parser().type_id();
    let possible: Vec<String> = a
        .get_possible_values()
        .iter()
        .filter(|p| !p.is_hide_set())
        .map(|p| p.get_name().to_string())
        .collect();
    let integer = [
        TypeId::of::<u8>(),
        TypeId::of::<u32>(),
        TypeId::of::<u64>(),
        TypeId::of::<usize>(),
        TypeId::of::<i64>(),
    ]
    .iter()
    .any(|t| vp == *t);
    let mut item = if !possible.is_empty() {
        json!({"type": "string", "enum": possible})
    } else if vp == TypeId::of::<f64>() || vp == TypeId::of::<f32>() {
        json!({"type": "number"})
    } else if integer {
        json!({"type": "integer"})
    } else {
        json!({"type": "string"})
    };
    let mut help = a.get_help().map(|h| h.to_string()).unwrap_or_default();
    if let Some(names) = a.get_value_names()
        && item["type"] == "string"
        && possible.is_empty()
    {
        let n: Vec<String> = names.iter().map(|n| n.to_string()).collect();
        help = format!("{} ({})", help.trim_end_matches('.'), n.join(" "))
            .trim()
            .to_string();
    }
    if let Some(d) = a.get_default_values().first() {
        item["default"] = match item["type"].as_str() {
            Some("integer") => d
                .to_str()
                .and_then(|s| s.parse::<i64>().ok())
                .map_or(Value::Null, |i| json!(i)),
            Some("number") => d
                .to_str()
                .and_then(|s| s.parse::<f64>().ok())
                .map_or(Value::Null, |f| json!(f)),
            _ => json!(d.to_string_lossy()),
        };
        if item["default"].is_null() {
            item.as_object_mut().unwrap().remove("default");
        }
    }
    let mut schema = match shape {
        Shape::Flag => json!({"type": "boolean"}),
        Shape::One => item,
        Shape::Many => {
            let mut arr = json!({"type": "array", "items": item});
            if a.is_required_set() {
                arr["minItems"] = json!(1);
            }
            arr
        }
    };
    if !help.is_empty() {
        schema["description"] = json!(help.replace('\n', " "));
    }
    ArgSpec {
        prop: match a.get_long() {
            Some(l) if !a.is_positional() => l.replace('-', "_"),
            _ => a.get_id().as_str().to_string(),
        },
        id: a.get_id().as_str().to_string(),
        long: a.get_long().map(str::to_string),
        positional: a.is_positional(),
        shape,
        required: a.is_required_set(),
        schema,
        json: false,
    }
}

impl ToolSpec {
    /// The tool's JSON Schema input.
    pub fn input_schema(&self) -> JsonObject {
        let mut props = Map::new();
        let mut required = Vec::new();
        for a in &self.args {
            props.insert(a.prop.clone(), a.schema.clone());
            if a.required {
                required.push(json!(a.prop));
            }
        }
        let mut s = json!({
            "type": "object",
            "properties": props,
            "additionalProperties": false,
        });
        if !required.is_empty() {
            s["required"] = Value::Array(required);
        }
        match s {
            Value::Object(o) => o,
            _ => unreachable!(),
        }
    }

    /// The command line for a call with `input`; `actor` is the default
    /// `--as` (the client's name). `Err` is a usage message.
    pub fn argv(&self, input: &JsonObject, actor: Option<&str>) -> Result<Vec<String>, String> {
        let input = &self.normalize(input)?;
        let mut argv = vec!["isoline".to_string()];
        argv.extend(self.path.iter().cloned());
        argv.extend(self.forced.iter().cloned());
        let mut positionals: Vec<(&ArgSpec, Vec<String>)> = Vec::new();
        for a in &self.args {
            let given = input.get(&a.prop).filter(|v| !v.is_null());
            let mut values = match given {
                // An inline JSON argument (`graph_apply.edits`): the command
                // reads text starting with `[` or `{` as the JSON itself.
                Some(v @ (Value::Array(_) | Value::Object(_))) if a.json => vec![v.to_string()],
                None => Vec::new(),
                Some(v) => values(&a.prop, v, a.shape)?,
            };
            if self.name == "session_events" && a.prop == "wait" && values.len() == 1 {
                let w: f64 = values[0].parse().map_err(|_| {
                    format!("`wait` must be a number of seconds, got `{}`", values[0])
                })?;
                values[0] = w.clamp(0.0, MAX_EVENTS_WAIT).to_string();
            }
            if a.prop == "as" && given.is_none() {
                let live = self.args.iter().any(|x| x.prop == "live");
                let live_on = input.get("live").and_then(Value::as_bool).unwrap_or(false);
                if let Some(name) = actor
                    && (!live || live_on)
                {
                    values.push(name.to_string());
                }
            }
            if a.positional {
                positionals.push((a, values));
                continue;
            }
            let long = format!("--{}", a.long.as_deref().unwrap_or(&a.prop));
            match a.shape {
                Shape::Flag => {
                    if values.first().is_some_and(|v| v == "true") {
                        argv.push(long);
                    }
                }
                _ => {
                    for v in values {
                        argv.push(format!("{long}={v}"));
                    }
                }
            }
        }
        // Positionals go after `--`, in order, so a value such as `-0.5`
        // is never read as a flag; a later one cannot skip an earlier one.
        let mut tail = Vec::new();
        let mut missing: Option<&str> = None;
        for (a, vs) in positionals {
            if vs.is_empty() {
                missing.get_or_insert(&a.prop);
                continue;
            }
            if let Some(m) = missing {
                return Err(format!("`{}` needs `{m}` as well", a.prop));
            }
            tail.extend(vs);
        }
        if !tail.is_empty() {
            argv.push("--".into());
            argv.extend(tail);
        }
        Ok(argv)
    }

    /// `input` with every property under its own name: an alias (`dst` for
    /// `to`, …) renamed, an unknown one refused with the tool's arguments
    /// listed.
    fn normalize(&self, input: &JsonObject) -> Result<JsonObject, String> {
        let has = |p: &str| self.args.iter().any(|a| a.prop == p);
        let mut out = JsonObject::new();
        for (k, v) in input {
            let prop = if has(k) {
                k.as_str()
            } else if let Some((_, to)) = ALIASES.iter().find(|(a, to)| a == k && has(to)) {
                to
            } else {
                let props: Vec<&str> = self.args.iter().map(|a| a.prop.as_str()).collect();
                let mut msg = format!("`{}` takes no argument `{k}`", self.name);
                if let Some(s) = isoline_lang::diag::suggest(k, props.iter().copied()) {
                    msg.push_str(&format!("; did you mean `{s}`?"));
                }
                msg.push_str(&format!(" (it takes: {})", props.join(", ")));
                return Err(msg);
            };
            if out.insert(prop.to_string(), v.clone()).is_some() {
                return Err(format!(
                    "`{}`: `{prop}` is given twice (`{k}` is another name for it)",
                    self.name
                ));
            }
        }
        Ok(out)
    }
}

/// Other names a tool takes an argument under, `(alias, argument)`: the
/// names the `graph` tools had before they took the edit-list format's
/// (#140), and `node` / `name` for one another.
const ALIASES: &[(&str, &str)] = &[
    ("dst", "to"),
    ("src", "from"),
    ("new", "to"),
    ("name", "node"),
    ("names", "nodes"),
    ("node", "name"),
    ("nodes", "names"),
];

/// A property's value(s) as command-line strings.
fn values(prop: &str, v: &Value, shape: Shape) -> Result<Vec<String>, String> {
    let one = |v: &Value| match v {
        Value::String(s) => Ok(s.clone()),
        Value::Number(n) => Ok(n.to_string()),
        Value::Bool(b) => Ok(b.to_string()),
        _ => Err(format!("`{prop}`: expected a string or a number, got {v}")),
    };
    match (shape, v) {
        (Shape::Flag, Value::Bool(b)) => Ok(vec![b.to_string()]),
        (Shape::Flag, _) => Err(format!("`{prop}`: expected true or false, got {v}")),
        (Shape::Many, Value::Array(a)) => a.iter().map(one).collect(),
        (Shape::One, Value::Array(_)) => Err(format!("`{prop}`: expected one value, got {v}")),
        (_, v) => Ok(vec![one(v)?]),
    }
}

/// What a tool call gives back, before it becomes an MCP result.
#[derive(Debug, Clone)]
pub struct Outcome {
    pub exit: u8,
    /// The `--json` lines the command printed, parsed (a line that is not
    /// JSON is kept as a string).
    pub messages: Vec<Value>,
    pub stdout: String,
    pub stderr: String,
}

/// Run `spec` with `input`, in-process.
pub fn call(spec: &ToolSpec, input: &JsonObject, actor: Option<&str>) -> Outcome {
    use clap::Parser;
    let argv = match spec.argv(input, actor) {
        Ok(a) => a,
        Err(m) => return usage(m),
    };
    let cli = match Cli::try_parse_from(&argv) {
        Ok(c) => c,
        Err(e) => {
            let msg = e.render().to_string();
            let msg = msg
                .lines()
                .take_while(|l| !l.starts_with("Usage:"))
                .collect::<Vec<_>>()
                .join("\n");
            return usage(msg.trim().trim_start_matches("error: ").to_string());
        }
    };
    let (exit, cap) = crate::out::capture(|| crate::cli::run(cli));
    Outcome {
        exit,
        messages: cap
            .stdout
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str(l).unwrap_or_else(|_| json!(l)))
            .collect(),
        stdout: cap.stdout,
        stderr: cap.stderr,
    }
}

fn usage(message: String) -> Outcome {
    let v = json!({"type": "error", "message": message});
    Outcome {
        exit: EXIT_USAGE,
        stdout: format!("{v}\n"),
        messages: vec![v],
        stderr: String::new(),
    }
}

impl Outcome {
    /// The isoline error code of a failed call: the editor's or a refused
    /// edit's (`not_found`, `refused`, `conflict`, …), else the first error
    /// diagnostic's (`E0201`, …),
    /// else one for the exit code (`diagnostics`, `usage`, `io`).
    pub fn error_code(&self) -> String {
        for m in &self.messages {
            if let Some(c) = m["error"]["code"].as_str() {
                return c.to_string();
            }
            // A refused `graph` edit: `not_found` or `refused`.
            if m["type"] == "error"
                && let Some(c) = m["code"].as_str()
            {
                return c.to_string();
            }
        }
        let diag = |d: &Value| {
            (d["severity"] == "error")
                .then(|| d["code"].as_str().map(str::to_string))
                .flatten()
        };
        for m in &self.messages {
            if m["type"] == "diagnostic"
                && let Some(c) = diag(m)
            {
                return c;
            }
            for d in m["diagnostics"].as_array().into_iter().flatten() {
                if let Some(c) = diag(d) {
                    return c;
                }
            }
        }
        match self.exit {
            EXIT_DIAGNOSTICS => "diagnostics",
            EXIT_USAGE => "usage",
            EXIT_IO => "io",
            _ => "error",
        }
        .to_string()
    }

    /// The first error message the command gave.
    pub fn error_message(&self) -> String {
        for m in &self.messages {
            for v in [&m["error"]["message"], &m["message"]] {
                if let Some(s) = v.as_str() {
                    return s.to_string();
                }
            }
        }
        for m in &self.messages {
            if m["type"] == "diagnostic" && m["severity"] == "error" {
                return m["message"].as_str().unwrap_or_default().to_string();
            }
        }
        let err = self.stderr.trim();
        if err.is_empty() {
            format!("failed with exit code {}", self.exit)
        } else {
            err.lines()
                .map(|l| l.trim().trim_start_matches("error").trim())
                .collect::<Vec<_>>()
                .join("\n")
        }
    }

    /// The MCP result: the JSON as text and as structured content; a tool
    /// error for a non-zero exit; a snapshot's PNG as an image too.
    pub fn result(&self, tool: &str) -> CallToolResult {
        let text = self.stdout.trim_end().to_string();
        if self.exit != 0 {
            let structured = json!({
                "ok": false,
                "code": self.error_code(),
                "message": self.error_message(),
                "exit_code": self.exit,
                "output": self.messages,
            });
            let mut r = CallToolResult::error(vec![ContentBlock::text(structured.to_string())]);
            r.structured_content = Some(structured);
            return r;
        }
        let mut content = vec![ContentBlock::text(if text.is_empty() {
            self.stderr.trim().to_string()
        } else {
            text
        })];
        if tool == "session_snapshot"
            && let Some(path) = self.messages.first().and_then(|m| m["path"].as_str())
            && let Ok(bytes) = std::fs::read(path)
        {
            content.push(ContentBlock::image(base64(&bytes), "image/png"));
        }
        let mut r = CallToolResult::success(content);
        r.structured_content = match self.messages.as_slice() {
            [one @ Value::Object(_)] => Some(one.clone()),
            many => Some(json!({ "messages": many })),
        };
        r
    }
}

fn base64(bytes: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for c in bytes.chunks(3) {
        let n = (u32::from(c[0]) << 16)
            | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
            | u32::from(*c.get(2).unwrap_or(&0));
        for i in 0..4 {
            if i <= c.len() {
                s.push(T[(n >> (18 - 6 * i)) as usize & 63] as char);
            } else {
                s.push('=');
            }
        }
    }
    s
}

/// The MCP server.
#[derive(Clone)]
pub struct Server {
    tools: Arc<Vec<ToolSpec>>,
    /// The binary this server runs from, to notice a reinstall (#157).
    watch: Option<Arc<BinaryWatch>>,
}

impl Default for Server {
    fn default() -> Self {
        Server {
            tools: Arc::new(tools()),
            watch: BinaryWatch::current().map(Arc::new),
        }
    }
}

/// How to restart the server, for the reinstall notice.
const RECONNECT: &str = "Reconnect the isoline MCP server to use the new one (Claude Code: /mcp, then reconnect isoline).";

/// `result` with the reinstall notice (#157): a `stale_binary` field in
/// its structured content and a text block saying what to do.
pub fn mark_stale(result: &mut CallToolResult, watch: &BinaryWatch) {
    let message = watch.notice("MCP server", RECONNECT);
    let field = json!({"path": watch.path().display().to_string(), "message": message});
    match &mut result.structured_content {
        Some(Value::Object(o)) => {
            o.insert("stale_binary".into(), field);
        }
        other => *other = Some(json!({"stale_binary": field})),
    }
    result.content.push(ContentBlock::text(message));
}

const INSTRUCTIONS: &str = "Tools are the isoline CLI's commands, one each (`graph_set` is \
`isoline graph set`), and return the command's --json output. Paths are relative to the \
directory the server was started in. `session_*` tools and `live: true` drive a running \
isoline editor; marks, toasts and live edits are labelled with this client's name unless \
`as` is given. A result with `stale_binary` means isoline was reinstalled while this server ran: ask the user to reconnect the isoline MCP server.";

impl ServerHandler for Server {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(
                Implementation::new("isoline", env!("CARGO_PKG_VERSION")).with_title("isoline"),
            )
            .with_instructions(INSTRUCTIONS)
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(
            self.tools
                .iter()
                .map(|t| Tool::new(t.name.clone(), t.description.clone(), t.input_schema()))
                .collect(),
        ))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let Some(spec) = self.tools.iter().find(|t| t.name == request.name).cloned() else {
            return Err(ErrorData::invalid_params(
                format!("no tool named `{}`", request.name),
                None,
            ));
        };
        let actor = context
            .client_info()
            .and_then(|c| isoline_session::sanitize_actor(&c.name));
        let input = request.arguments.unwrap_or_default();
        let mut outcome = tokio::task::spawn_blocking(move || {
            let o = call(&spec, &input, actor.as_deref());
            o.result(&spec.name)
        })
        .await
        .map_err(|e| ErrorData::internal_error(format!("the command panicked: {e}"), None))?;
        // A reinstall while the server runs (#157), on every result from
        // then on. (Not as a log message: MCP logging is deprecated,
        // SEP-2577.)
        if let Some(w) = self.watch.as_deref()
            && w.stale()
        {
            mark_stale(&mut outcome, w);
        }
        Ok(outcome.into())
    }
}

/// Serve MCP on `transport` until the client hangs up.
pub async fn serve<T, E, A>(transport: T) -> Result<(), String>
where
    T: rmcp::transport::IntoTransport<RoleServer, E, A>,
    E: std::error::Error + Send + Sync + 'static,
{
    let running = Server::default()
        .serve(transport)
        .await
        .map_err(|e| e.to_string())?;
    running.waiting().await.map_err(|e| e.to_string())?;
    Ok(())
}

/// `isoline mcp`: serve on stdin/stdout.
pub fn stdio() -> u8 {
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            errln!("error: isoline mcp: {e}");
            return EXIT_IO;
        }
    };
    match rt.block_on(serve(rmcp::transport::stdio())) {
        Ok(()) => 0,
        Err(e) => {
            errln!("error: isoline mcp: {e}");
            EXIT_IO
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool(name: &str) -> ToolSpec {
        tools().into_iter().find(|t| t.name == name).unwrap()
    }

    fn obj(v: Value) -> JsonObject {
        match v {
            Value::Object(o) => o,
            _ => panic!(),
        }
    }

    #[test]
    fn base64_matches_the_rfc() {
        for (i, o) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64(i.as_bytes()), o);
        }
    }

    #[test]
    fn argv_follows_the_command_line() {
        let set = tool("graph_set");
        let a = set
            .argv(
                &obj(
                    json!({"file": "g.isoline", "dst": "m.soft", "value": "-0.5", "dry_run": true}),
                ),
                Some("claude"),
            )
            .unwrap();
        assert_eq!(
            a,
            [
                "isoline",
                "graph",
                "set",
                "--json",
                "--dry-run",
                "--",
                "g.isoline",
                "m.soft",
                "-0.5"
            ]
        );
        // --as only with --live, and the client's name by default.
        let a = set
            .argv(
                &obj(json!({"file": "g.isoline", "dst": "m.soft", "value": "1", "live": true})),
                Some("claude"),
            )
            .unwrap();
        assert!(a.contains(&"--as=claude".to_string()), "{a:?}");
        let a = set
            .argv(
                &obj(json!({"file": "g", "dst": "m", "value": "1", "live": true, "as": "me"})),
                Some("claude"),
            )
            .unwrap();
        assert!(a.contains(&"--as=me".to_string()), "{a:?}");
        let check = tool("check");
        let a = check
            .argv(
                &obj(json!({"paths": ["a.isoline"], "param": ["k=2"], "seed": 3})),
                None,
            )
            .unwrap();
        assert_eq!(
            a,
            [
                "isoline",
                "check",
                "--message-format",
                "json",
                "--param=k=2",
                "--seed=3",
                "--",
                "a.isoline"
            ]
        );
        assert!(check.argv(&obj(json!({"nope": 1})), None).is_err());
        let ev = tool("session_events");
        let a = ev.argv(&obj(json!({"wait": 600})), None).unwrap();
        assert!(a.contains(&"--wait=30".to_string()), "{a:?}");
        let nodes = tool("nodes");
        assert!(nodes.argv(&obj(json!({"name": "x"})), None).is_err());
    }

    #[test]
    fn every_tool_has_a_sound_schema() {
        let all = tools();
        let names: Vec<&str> = all.iter().map(|t| t.name.as_str()).collect();
        for n in [
            "check",
            "build",
            "fmt",
            "nodes",
            "graph_show",
            "graph_node",
            "graph_deps",
            "graph_users",
            "graph_doc",
            "graph_set",
            "graph_apply",
            "session_ls",
            "session_state",
            "session_events",
            "session_select",
            "session_focus",
            "session_frame",
            "session_mark",
            "session_unmark",
            "session_toast",
            "session_snapshot",
            "session_gpu_reset",
        ] {
            assert!(names.contains(&n), "{n} missing from {names:?}");
        }
        for t in &all {
            let s = t.input_schema();
            let props = s["properties"].as_object().unwrap();
            assert_eq!(props.len(), t.args.len(), "{}: duplicate property", t.name);
            assert!(!props.contains_key("json"), "{}", t.name);
            assert!(!props.contains_key("message_format"), "{}", t.name);
        }
        let seed = &tool("check").input_schema()["properties"]["seed"];
        assert_eq!(seed["type"], "integer");
        let frame = &tool("session_frame").input_schema()["properties"]["what"];
        assert_eq!(frame["enum"], json!(["all", "selection"]));
        let rm = tool("graph_rm").input_schema();
        assert_eq!(rm["required"], json!(["file", "nodes"]));
        assert_eq!(rm["properties"]["nodes"]["type"], "array");
        // Integers default to integers; formats are an enum.
        let since = &tool("session_events").input_schema()["properties"]["since"];
        assert_eq!(since["default"], json!(0), "{since}");
        assert!(since["default"].is_u64(), "{since}");
        let format = &tool("build").input_schema()["properties"]["format"];
        assert_eq!(format["enum"], json!(["png", "exr"]), "{format}");
        // The tools take the edit-list format's names (#140).
        let props = |t: &str| -> Vec<String> {
            let s = tool(t).input_schema();
            s["properties"]
                .as_object()
                .unwrap()
                .keys()
                .cloned()
                .collect()
        };
        for (t, want) in [
            ("graph_set", ["to", "value"].as_slice()),
            ("graph_wire", &["from", "to"]),
            ("graph_rename", &["node", "to"]),
            ("graph_set_code", &["node", "code"]),
        ] {
            let p = props(t);
            for w in want {
                assert!(p.iter().any(|x| x == w), "{t}: {w} missing from {p:?}");
            }
        }
    }

    /// Every property of every tool says what it is: the schemas are
    /// enough without the docs (#140).
    #[test]
    fn every_property_has_a_description() {
        let mut missing = Vec::new();
        for t in tools() {
            let s = t.input_schema();
            for (k, p) in s["properties"].as_object().unwrap() {
                let d = p["description"].as_str().unwrap_or("");
                // More than the bare value name clap would give, `(FILE)`.
                let bare = d.starts_with('(') && d.ends_with(')') && !d.contains(' ');
                if d.is_empty() || bare {
                    missing.push(format!("{}.{k}", t.name));
                }
            }
        }
        assert!(missing.is_empty(), "no description: {missing:?}");
    }

    #[test]
    fn aliases_inline_edits_and_unknown_arguments() {
        let set = tool("graph_set");
        let a = set
            .argv(
                &obj(json!({"file": "g", "dst": "m.soft", "value": "1"})),
                None,
            )
            .unwrap();
        assert_eq!(a[a.len() - 2..], ["m.soft", "1"], "{a:?}");
        let e = set
            .argv(&obj(json!({"file": "g", "node": "m", "value": "1"})), None)
            .unwrap_err();
        assert!(e.contains("it takes: file, to, value"), "{e}");
        let e = set
            .argv(
                &obj(json!({"file": "g", "dst": "m.a", "to": "m.a", "value": "1"})),
                None,
            )
            .unwrap_err();
        assert!(e.contains("twice"), "{e}");
        let apply = tool("graph_apply");
        let edits = json!([{"op": "set", "to": "m.soft", "value": 1}]);
        let a = apply
            .argv(&obj(json!({"file": "g", "edits": edits})), None)
            .unwrap();
        assert_eq!(a.last().unwrap(), &edits.to_string());
        let s = apply.input_schema();
        assert!(s["properties"]["edits"]["anyOf"].is_array(), "{s:?}");
    }
}
