//! The tools of other programs, over the Model Context Protocol.
//!
//! The servers start in the background when a session opens. The model has their tools from the
//! first message on. When there is much to read, the long ones come with a few lines each, and the rest
//! is given at their first call: the list never changes, so the provider keeps it in its cache.

use std::{
    collections::{HashMap, HashSet},
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail};
use rmcp::{
    model::{CallToolRequestParams, ClientCapabilities, ClientConfig, Implementation},
    service::{ClientLifecycleMode, Peer, RoleClient, RunningService, serve_client_with_lifecycle},
    transport::{
        StreamableHttpClientTransport, async_rw::AsyncRwTransport,
        streamable_http_client::StreamableHttpClientTransportConfig,
    },
};
use serde_json::{Value, json};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use windows_sys::Win32::System::Threading::{CREATE_NO_WINDOW, CREATE_SUSPENDED};

use crate::{
    config::Mcp,
    media,
    shell::{self, Job},
};

const START: Duration = Duration::from_secs(45);
const LONGEST_CALL: Duration = Duration::from_secs(600);
/// What a service accepts as the name of a tool.
const LONGEST_NAME: usize = 64;
const DESCRIPTION: usize = 4_000;
const INSTRUCTIONS: usize = 32 * 1024;
/// Up to there, in bytes, the tools of the servers are all given whole.
const ROOM: usize = 8_000;
/// A shorter one is given whole all the same.
const LONG: usize = 900;
/// The first sentences of a long one, as many as fit: what it does, then when to use it.
const START_OF_IT: usize = 260;
const PREFIX: &str = "mcp__";

/// Reads the servers as ACP gives them. `allow` has the tools that the client answers for: their
/// names, by server. It starts these servers itself, and a project cannot write there.
pub fn given(servers: &Value, allow: &Value) -> Vec<Mcp> {
    let text = |value: &Value| value.as_str().unwrap_or_default().to_string();
    let pairs = |list: &Value| -> HashMap<String, String> {
        let list = list.as_array().into_iter().flatten();
        list.map(|pair| (text(&pair["name"]), text(&pair["value"]))).collect()
    };
    let servers = servers.as_array().into_iter().flatten().map(|server| Mcp {
        name: text(&server["name"]),
        command: server["command"].as_str().map(PathBuf::from),
        args: server["args"].as_array().into_iter().flatten().map(text).collect(),
        env: pairs(&server["env"]),
        url: server["url"].as_str().map(Into::into),
        headers: pairs(&server["headers"]),
        allow: allow[text(&server["name"])].as_array().into_iter().flatten().map(text).collect(),
    });
    servers.collect()
}

pub struct Tool {
    /// The name that the model uses.
    pub name: String,
    pub server: String,
    pub own_name: String,
    /// What the model is told.
    pub told: Value,
    /// The rest, which it reads at its first call. None: it was told all.
    pub guide: Option<String>,
    /// What its arguments are, as the server says it.
    pub schema: Value,
    pub free: bool,
    pub peer: Peer<RoleClient>,
}

/// The servers that answered.
#[derive(Default)]
pub struct Connected {
    pub names: Vec<String>,
    pub tools: Vec<Tool>,
    /// In words, those that did not.
    pub problems: Vec<String>,
    /// What the servers want the model to know. SEMPER gives the rules of the user this way.
    pub instructions: String,
    _links: Vec<Link>,
}

/// Dropped, it stops the server and all that it started.
struct Link {
    _service: RunningService<RoleClient, ClientConfig>,
    _process: Option<Process>,
}

struct Process {
    _child: tokio::process::Child,
    _job: Job,
}

/// The servers of a session, that may still be starting.
pub struct Servers(watch::Receiver<Option<Arc<Connected>>>);

impl Servers {
    pub fn none() -> Self {
        Self(watch::channel(Some(Arc::default())).1)
    }

    pub fn start(servers: Vec<Mcp>, cwd: PathBuf, logs: PathBuf) -> Self {
        if servers.is_empty() {
            return Self::none();
        }
        let (send, receive) = watch::channel(None);
        tokio::spawn(async move {
            // If the session is closed before the end, the servers go with it.
            tokio::select! {
                connected = connect(servers, &cwd, &logs) => {
                    let _ = send.send(Some(Arc::new(connected)));
                }
                () = send.closed() => {}
            }
        });
        Self(receive)
    }

    pub async fn ready(&self) -> Arc<Connected> {
        let mut servers = self.0.clone();
        let ready = servers.wait_for(Option::is_some).await;
        ready.ok().and_then(|ready| ready.clone()).unwrap_or_default()
    }
}

async fn connect(servers: Vec<Mcp>, cwd: &Path, logs: &Path) -> Connected {
    let links = servers.iter().enumerate().map(|(index, server)| async move {
        let log = logs.join(format!("mcp-{index}.log"));
        let link = async {
            let link = open(server, cwd, &log).await?;
            let tools = link._service.list_all_tools().await.context("cannot list its tools")?;
            anyhow::Ok((link, tools))
        };
        tokio::time::timeout(START, link).await.unwrap_or_else(|_| Err(anyhow!("it is silent")))
    });
    let links = futures_util::future::join_all(links).await;
    let mut all = Connected::default();
    let mut names = HashSet::new();
    for (server, link) in servers.iter().zip(links) {
        let (link, tools) = match link {
            Ok(link) => link,
            Err(error) => {
                all.problems
                    .push(format!("the MCP server {} does not work: {error:#}", server.name));
                continue;
            }
        };
        all.names.push(server.name.clone());
        let said = link._service.peer_info().and_then(|info| info.instructions.clone());
        if let Some(said) = said.filter(|said| !said.trim().is_empty()) {
            let said = &said[..said.floor_char_boundary(INSTRUCTIONS)];
            all.instructions
                .push_str(&format!("\n# From the tools of {}\n\n{said}\n", server.name));
        }
        for tool in tools {
            let name = unique(&server.name, &tool.name, &mut names);
            let mut description = tool.description.as_deref().unwrap_or_default().to_string();
            description.truncate(description.floor_char_boundary(DESCRIPTION));
            let told = json!({ "type": "function", "function": { "name": name,
                "description": description, "parameters": *tool.input_schema } });
            let schema = Value::Object((*tool.input_schema).clone());
            let own_name = tool.name.to_string();
            let free = server.allow.contains(&own_name);
            let peer = link._service.peer().clone();
            all.tools.push(Tool {
                name,
                server: server.name.clone(),
                own_name,
                told,
                guide: None,
                schema,
                free,
                peer,
            });
        }
        all._links.push(link);
    }
    if all.tools.iter().map(|tool| tool.told.to_string().len()).sum::<usize>() > ROOM {
        for tool in &mut all.tools {
            if let Some((told, guide)) = in_short(&tool.told) {
                (tool.told, tool.guide) = (told, Some(guide));
            }
        }
    }
    all
}

/// The beginning of a long tool, and what is left to tell.
fn in_short(told: &Value) -> Option<(Value, String)> {
    if told.to_string().len() <= LONG {
        return None;
    }
    let about = &told["function"];
    let name = about["name"].as_str()?;
    let description = about["description"].as_str()?;
    let ends = description.match_indices(". ").map(|(at, _)| at + 1).chain([description.len()]);
    let whole = ends.take_while(|end| *end <= START_OF_IT).last();
    let start = &description[..whole.unwrap_or(description.floor_char_boundary(START_OF_IT))];
    let end = if whole.is_none() { "\u{2026}" } else { "" };
    let short = json!({ "type": "function", "function": { "name": name,
        "description": format!("{start}{end} Its first call, with {{}}, only tells how to use it."),
        "parameters": { "type": "object", "properties": {}, "additionalProperties": true } } });
    let guide = format!(
        "[Nunc] Nothing was done yet. This is how to use {name}: now call it with its arguments.\n\n\
         {description}\n\nIts arguments, as a JSON schema:\n{}",
        about["parameters"]
    );
    Some((short, guide))
}

/// Gives back their type to arguments that came as text, such as "true" for true. Some services do
/// that when the model was not told the fields, whatever the model wrote.
pub fn fit(value: &mut Value, schema: &Value, root: &Value) {
    let named = schema["$ref"].as_str().and_then(|name| root.pointer(name.trim_start_matches('#')));
    let schema = named.unwrap_or(schema);
    if let Value::String(text) = value {
        let either = ["anyOf", "oneOf"].iter().filter_map(|key| schema[*key].as_array()).flatten();
        let types: Vec<&str> = std::iter::once(schema)
            .chain(either)
            .flat_map(|one| match &one["type"] {
                Value::Array(types) => types.iter().filter_map(Value::as_str).collect(),
                one => one.as_str().into_iter().collect::<Vec<_>>(),
            })
            .collect();
        let expected = |read: &Value| {
            types.iter().any(|name| match *name {
                "boolean" => read.is_boolean(),
                "integer" => read.is_i64() || read.is_u64(),
                "number" => read.is_number(),
                "array" => read.is_array(),
                "object" => read.is_object(),
                "null" => read.is_null(),
                _ => false,
            })
        };
        if !types.contains(&"string")
            && let Ok(read) = serde_json::from_str(text)
            && expected(&read)
        {
            *value = read;
        }
    }
    match value {
        Value::Object(fields) => {
            for (name, field) in fields {
                fit(field, &schema["properties"][name.as_str()], root);
            }
        }
        Value::Array(items) => {
            items.iter_mut().for_each(|item| fit(item, &schema["items"], root));
        }
        _ => {}
    }
}

fn unique(server: &str, tool: &str, names: &mut HashSet<String>) -> String {
    let plain = |text: &str| -> String {
        let kept = |c: char| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' };
        text.chars().map(kept).collect()
    };
    let whole = format!("{PREFIX}{}__{}", plain(server), plain(tool));
    let mut name: String = whole.chars().take(LONGEST_NAME).collect();
    let mut count = 1;
    while !names.insert(name.clone()) {
        count += 1;
        let end = format!("_{count}");
        name = whole.chars().take(LONGEST_NAME - end.len()).collect::<String>() + &end;
    }
    name
}

async fn open(server: &Mcp, cwd: &Path, log: &Path) -> Result<Link> {
    // Since 2026 there is no greeting any more: a server is first asked which kind it is.
    let any = ClientLifecycleMode::Auto {
        preferred_versions: vec![rmcp::model::ProtocolVersion::LATEST],
        legacy_version: None,
    };
    let me = || {
        let name = Implementation::new("nunc", env!("CARGO_PKG_VERSION"));
        ClientConfig::new(ClientCapabilities::default(), name)
    };
    if let Some(url) = &server.url {
        let mut headers = HashMap::new();
        for (name, value) in &server.headers {
            headers
                .insert(name.parse().context("bad header")?, value.parse().context("bad header")?);
        }
        let config = StreamableHttpClientTransportConfig::with_uri(&**url).custom_headers(headers);
        // Its own client: a header may hold a key, and only follows to the same place.
        let link = StreamableHttpClientTransport::from_config(config);
        let service = serve_client_with_lifecycle(me(), link, any).await?;
        return Ok(Link { _service: service, _process: None });
    }
    let command = server.command.as_ref().context("it has no command and no address")?;
    let command = program(command)?;
    // An old server may stop at a question that it does not know: it then starts again.
    let mut last = None;
    for mode in [any, ClientLifecycleMode::Initialize] {
        let (process, output, input) = start(&command, server, cwd, log)?;
        let link = AsyncRwTransport::new_client(output, input);
        match serve_client_with_lifecycle(me(), link, mode).await {
            Ok(service) => return Ok(Link { _service: service, _process: Some(process) }),
            Err(error) => last = Some(error),
        }
    }
    let why = std::fs::read(log).unwrap_or_default();
    let why = String::from_utf8_lossy(&why[why.len().saturating_sub(500)..]).trim().to_string();
    bail!("{}{}{why}", last.context("no answer")?, if why.is_empty() { "" } else { "\n" })
}

type Pipes = (Process, tokio::process::ChildStdout, tokio::process::ChildStdin);

fn start(command: &Path, server: &Mcp, cwd: &Path, log: &Path) -> Result<Pipes> {
    if let Some(folder) = log.parent() {
        std::fs::create_dir_all(folder)?;
    }
    let mut process = std::process::Command::new(command);
    process
        .args(&server.args)
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(std::fs::File::create(log)?)
        .creation_flags(CREATE_SUSPENDED | CREATE_NO_WINDOW);
    for name in shell::secrets() {
        process.env_remove(name);
    }
    process.envs(&server.env);
    let mut child = tokio::process::Command::from(process)
        .kill_on_drop(true)
        .spawn()
        .context("cannot start the program")?;
    let handle = child.raw_handle().context("it ended at once")?;
    let job = shell::hold(handle, child.id().context("it ended at once")?)?;
    let output = child.stdout.take().context("no output")?;
    let input = child.stdin.take().context("no input")?;
    Ok((Process { _child: child, _job: job }, output, input))
}

/// Windows finds only the `.exe` alone, and `npx` is a `.cmd`.
fn program(command: &Path) -> Result<PathBuf> {
    let ends = ["exe", "cmd", "bat"];
    let named =
        command.extension().is_some_and(|end| ends.iter().any(|e| end.eq_ignore_ascii_case(e)));
    let folders: Vec<PathBuf> = if command.components().count() > 1 {
        vec![PathBuf::new()]
    } else {
        let path = std::env::var_os("PATH").unwrap_or_default();
        std::env::split_paths(&path).filter(|folder| folder.is_absolute()).collect()
    };
    for folder in folders {
        let place = folder.join(command);
        if named && place.is_file() {
            return Ok(place);
        }
        for end in ends {
            let mut whole = place.clone().into_os_string();
            whole.push(format!(".{end}"));
            if Path::new(&whole).is_file() {
                return Ok(whole.into());
            }
        }
    }
    bail!("the program {} was not found", command.display())
}

/// Calls a tool. Gives its words, its images, and whether it failed.
pub async fn call(
    peer: &Peer<RoleClient>,
    name: String,
    arguments: Value,
    cancel: &CancellationToken,
) -> Result<(String, Vec<Vec<u8>>, bool)> {
    let mut asked = CallToolRequestParams::new(name);
    if let Value::Object(arguments) = arguments {
        asked = asked.with_arguments(arguments);
    }
    // Left before its end, the call is cancelled on the server too.
    let result = tokio::select! {
        result = tokio::time::timeout(LONGEST_CALL, peer.call_tool(asked)) => {
            result.context("the tool did not answer in 10 minutes")??
        }
        () = cancel.cancelled() => bail!("stopped"),
    };
    let failed = result.is_error == Some(true);
    let result = serde_json::to_value(result)?;
    let (words, images) = words(&result);
    Ok((shell::shorten(&words, shell::HEAD, shell::TAIL, "ask for less"), images, failed))
}

fn words(result: &Value) -> (String, Vec<Vec<u8>>) {
    let mut images = Vec::new();
    let blocks = result["content"].as_array().into_iter().flatten().map(|block| {
        let text = |value: &Value| value.as_str().unwrap_or_default().to_string();
        match block["type"].as_str() {
            Some("text") => text(&block["text"]),
            Some("resource") if block["resource"]["text"].is_string() => {
                text(&block["resource"]["text"])
            }
            Some("resource_link") => format!("[{}: {}]", text(&block["name"]), text(&block["uri"])),
            Some("image") => match media::decode(block["data"].as_str().unwrap_or_default()) {
                Ok(image) => {
                    images.push(image);
                    "[image]".into()
                }
                Err(error) => format!("[image not shown: {error:#}]"),
            },
            other => format!("[{} not shown]", other.unwrap_or("content")),
        }
    });
    let text = blocks.collect::<Vec<_>>().join("\n");
    let text = match &result["structuredContent"] {
        Value::Null if text.is_empty() => "(no content)".into(),
        Value::Null => text,
        data if text.is_empty() => data.to_string(),
        _ => text,
    };
    (text, images)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_accepted_and_never_the_same() {
        let mut names = HashSet::new();
        assert_eq!(unique("my notes", "read.all", &mut names), "mcp__my_notes__read_all");
        assert_eq!(unique("my notes", "read all", &mut names), "mcp__my_notes__read_all_2");
        let long = "x".repeat(80);
        let two = [unique("s", &long, &mut names), unique("s", &long, &mut names)];
        assert!(two[0] != two[1] && two.iter().all(|name| name.len() <= LONGEST_NAME));
    }

    #[test]
    fn a_long_tool_is_told_by_its_first_sentences() {
        let told = |description: &str| {
            json!({ "type": "function", "function": { "name": "mcp__s__draw",
                "description": description, "parameters": { "required": ["shapes"] } } })
        };
        assert!(in_short(&told("Draws.")).is_none());
        let long = format!("Draws shapes. Use it for a plan. {}.", "Never two alike, ".repeat(60));
        let (short, guide) = in_short(&told(&long)).unwrap();
        let start = short["function"]["description"].as_str().unwrap();
        assert!(start.starts_with("Draws shapes. Use it for a plan. Its first call"));
        assert!(short.to_string().len() < LONG && !short.to_string().contains("alike"));
        assert!(guide.contains("alike") && guide.contains("\"shapes\""));
        let endless = in_short(&told(&"\u{e9}".repeat(900))).unwrap().0;
        assert!(endless.to_string().len() < LONG);
    }

    #[test]
    fn arguments_get_their_type_back() {
        let schema = json!({ "type": "object", "properties": {
            "copy": { "type": "boolean" }, "note": { "type": "string" }, "free": {},
            "most": { "type": ["integer", "null"] },
            "either": { "anyOf": [{ "type": "string" }, { "type": "number" }] },
            "shapes": { "type": "array", "items": { "$ref": "#/$defs/shape" } } },
            "$defs": { "shape": { "type": "object", "properties": {
                "sides": { "type": "integer" }, "name": { "type": "string" } } } } });
        let mut given = json!({ "copy": "false", "note": "true", "free": "1", "most": "3",
            "either": "4", "shapes": "[{\"sides\":\"4\",\"name\":\"5\"}]", "unknown": "6" });
        fit(&mut given, &schema, &schema);
        let expected = json!({ "copy": false, "note": "true", "free": "1", "most": 3,
            "either": "4", "shapes": [{ "sides": 4, "name": "5" }], "unknown": "6" });
        assert_eq!(given, expected);
        // What is wrong stays as it is: the server says why.
        let mut wrong = json!({ "copy": "perhaps", "shapes": "{}" });
        fit(&mut wrong, &schema, &schema);
        assert_eq!(wrong, json!({ "copy": "perhaps", "shapes": "{}" }));
    }

    #[test]
    fn a_result_becomes_words() {
        let image = json!({ "type": "image", "data": "iVBORw0KGgo=" });
        let mixed = json!({ "content": [{ "type": "text", "text": "a" }, image] });
        let (text, images) = words(&mixed);
        assert_eq!((&*text, images.len()), ("a\n[image]", 1));
        let broken = json!({ "content": [{ "type": "image", "data": "AAAA" }] });
        assert!(words(&broken).0.starts_with("[image not shown"));
        let data = json!({ "content": [], "structuredContent": { "n": 1 } });
        assert_eq!(words(&data).0, "{\"n\":1}");
    }

    #[test]
    fn a_program_is_found_as_windows_does() {
        assert!(program(Path::new("cmd")).unwrap().is_file());
        assert!(program(Path::new("C:/Windows/System32/cmd.exe")).is_ok());
        assert!(program(Path::new("no-such-program")).is_err());
    }
}
