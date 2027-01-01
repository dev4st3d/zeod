//! Provider catalogs. Keep provider credentials and process output out of the UI.
use super::{
    agy,
    codex::{self, CatalogClient, CodexEvent, CodexWorker},
};
use serde_json::{Value, json};
use std::{
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Provider {
    Codex,
    Agy,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Page {
    Mcp,
    Plugins,
    Skills,
    Hooks,
    Agents,
    Apps,
}
impl Page {
    pub(crate) fn title(self) -> &'static str {
        match self {
            Self::Mcp => "MCP",
            Self::Plugins => "Plugins",
            Self::Skills => "Skills",
            Self::Hooks => "Hooks",
            Self::Agents => "Agents",
            Self::Apps => "Apps",
        }
    }
}
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Action {
    PaneServer(String, String),
    Forget(String),
    Add(String, String),
    Install(String),
    Remove(String),
    Toggle(String, bool),
    Login(String),
    Reload,
    Upgrade,
    Insert(String, Option<Value>),
    Agent(String),
    Reveal(PathBuf),
    Connect(String),
}
#[derive(Clone, Debug, Default)]
pub(crate) struct Row {
    pub name: String,
    pub detail: String,
    pub items: Vec<String>,
    pub actions: Vec<(&'static str, Action)>,
}
impl Row {
    fn new(name: &str, detail: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            detail: detail.into(),
            ..Self::default()
        }
    }
    fn toggle(&mut self, key: &str, enabled: bool) {
        self.actions.push((
            if enabled { "Disable" } else { "Enable" },
            Action::Toggle(key.into(), !enabled),
        ))
    }
}
#[derive(Clone)]
pub(crate) struct Source {
    pub servers: Vec<Server>,
    pub provider: Provider,
    pub cwd: PathBuf,
    pub client: Option<CatalogClient>,
    pub commands: Vec<(String, String)>,
    pub in_pane: bool,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Server {
    pub name: String,
    command: Option<Vec<String>>,
    url: Option<String>,
    tool_timeout_sec: Option<u64>,
}
impl Server {
    pub(crate) fn parse(name: &str, target: &str) -> Result<Self> {
        mcp_args(Provider::Codex, name, target)?;
        let command = serde_json::from_str::<Vec<String>>(target).ok();
        Ok(Self {
            name: name.into(),
            url: command.is_none().then(|| target.into()),
            command,
            tool_timeout_sec: None,
        })
    }
    pub(crate) fn internal_http(name: &str, url: String, tool_timeout_sec: u64) -> Self {
        Self {
            name: name.into(),
            command: None,
            url: Some(url),
            tool_timeout_sec: Some(tool_timeout_sec),
        }
    }
    pub(crate) fn acp(&self) -> Value {
        if let Some(args) = &self.command {
            json!({"name":self.name,"command":args[0],"args":args[1..],"env":[]})
        } else {
            json!({"name":self.name,"type":"http","url":self.url,"headers":[]})
        }
    }
    pub(crate) fn codex(&self) -> Value {
        if let Some(args) = &self.command {
            json!({"command":args[0],"args":args[1..]})
        } else if let Some(timeout) = self.tool_timeout_sec {
            json!({"url":self.url,"tool_timeout_sec":timeout})
        } else {
            json!({"url":self.url})
        }
    }
}
type Result<T> = std::result::Result<T, &'static str>;
const FAILED: &str = "Provider unavailable. Check the CLI version and sign-in, then refresh.";
const INVALID: &str = "Use a name with letters, digits, underscores or hyphens.";
fn valid(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 160
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c))
}
fn plugin_key(key: &str) -> bool {
    key.split_once('@')
        .is_some_and(|(plugin, market)| valid(plugin) && valid(market))
}
fn entries(v: &Value) -> impl Iterator<Item = &Value> {
    v.as_array().into_iter().flatten()
}
fn field<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or_default()
}
fn home() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
}
fn codex_home() -> Option<PathBuf> {
    std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .or_else(|| home().map(|p| p.join(".codex")))
}

fn cli(provider: Provider, cwd: &Path, args: &[&str]) -> Result<String> {
    let bin = match provider {
        Provider::Agy => agy::discover_agy_binary(),
        Provider::Codex => codex::binary(),
    }
    .ok_or(FAILED)?;
    // Windows batch shims reinterpret arguments. Never pass user input through a shell.
    if cfg!(windows)
        && bin
            .extension()
            .is_some_and(|e| !e.eq_ignore_ascii_case("exe"))
    {
        return Err("Use a native CLI executable on PATH to manage capabilities.");
    }
    let mut cmd = Command::new(bin);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let mut child = cmd
        .current_dir(cwd)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|_| FAILED)?;
    let stdout = child.stdout.take().ok_or(FAILED)?;
    let reader = thread::spawn(move || {
        let mut s = String::new();
        stdout
            .take(8 * 1024 * 1024)
            .read_to_string(&mut s)
            .map(|_| s)
    });
    let start = Instant::now();
    let timeout = if args.contains(&"login") || args.contains(&"install") || args.contains(&"add") {
        120
    } else {
        30
    };
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(Some(_)) => {
                return Err(
                    "The CLI declined this request. Check the provider configuration and retry.",
                );
            }
            Ok(None) if start.elapsed() < Duration::from_secs(timeout) => {
                thread::sleep(Duration::from_millis(75))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("The provider timed out. Refresh to check the current state.");
            }
        }
    }
    reader.join().map_err(|_| FAILED)?.map_err(|_| FAILED)
}
fn mcp_args(provider: Provider, name: &str, target: &str) -> Result<Vec<String>> {
    if !valid(name) {
        return Err(INVALID);
    }
    let mut args = vec!["mcp".to_string(), "add".into(), name.into()];
    if target.starts_with('[') {
        let parts: Vec<String> = serde_json::from_str(target)
            .map_err(|_| "Use a JSON array of executable and arguments.")?;
        if parts.is_empty() || parts[0].trim().is_empty() || parts[0].starts_with('-') {
            return Err("Enter an executable first.");
        }
        args.push("--".into());
        args.extend(parts);
    } else {
        let url =
            url::Url::parse(target).map_err(|_| "Enter an HTTPS URL or JSON command array.")?;
        if !(url.scheme() == "https"
            || url.scheme() == "http"
                && matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")))
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err("Use HTTPS or localhost, without credentials or query parameters.");
        }
        if provider == Provider::Codex {
            args.push("--url".into())
        }
        args.push(target.into());
    }
    Ok(args)
}
impl Source {
    fn cli(&self, args: &[&str]) -> Result<String> {
        cli(self.provider, &self.cwd, args)
    }
    fn rpc(&self, method: &'static str, params: Value) -> Result<Value> {
        self.client
            .as_ref()
            .and_then(|c| c.call(method, params))
            .ok_or(FAILED)
    }
    pub(crate) fn run(mut self, page: Page, action: Option<Action>) -> Result<Vec<Row>> {
        let mut worker = None;
        if self.provider == Provider::Codex
            && self.client.is_none()
            && (!matches!(page, Page::Agents | Page::Plugins)
                || matches!(action, Some(Action::Toggle(..))))
        {
            let w = CodexWorker::spawn(self.cwd.clone()).map_err(|_| FAILED)?;
            let rx = w.events();
            let start = Instant::now();
            loop {
                match rx.try_recv() {
                    Ok(CodexEvent::Ready) => break,
                    Ok(CodexEvent::Exited(_)) | Err(async_channel::TryRecvError::Closed) => {
                        return Err(FAILED);
                    }
                    _ if start.elapsed() > Duration::from_secs(18) => return Err(FAILED),
                    _ => thread::sleep(Duration::from_millis(50)),
                }
            }
            self.client = Some(w.catalog());
            worker = Some(w);
        }
        if let Some(a) = action {
            self.apply(page, a)?;
        }
        let result = match page {
            Page::Plugins => self.plugins(),
            Page::Agents => self.agents(),
            Page::Mcp if self.provider == Provider::Agy => {
                Ok(agy_servers(&self.cli(&["mcp", "list"])?))
            }
            Page::Skills if self.provider == Provider::Agy => Ok(self.agy_skills()),
            Page::Hooks if self.provider == Provider::Agy => self.agy_hooks(),
            _ => self.codex_rows(page),
        };
        drop(worker);
        if page != Page::Mcp {
            return result;
        }
        let mut rows = match result {
            Ok(rows) => rows,
            Err(_) if !self.servers.is_empty() => {
                vec![Row::new("Provider catalog unavailable", "Refresh to retry")]
            }
            Err(e) => return Err(e),
        };
        for server in &self.servers {
            let mut row = Row::new(&server.name, "This pane · applies on chat start or resume");
            if let Some(i) = rows.iter().position(|r| r.name == server.name) {
                let live = rows.remove(i);
                row.items = live.items;
                row.detail.push_str(&format!(" · {}", live.detail));
            }
            row.actions
                .push(("Forget", Action::Forget(server.name.clone())));
            rows.insert(0, row);
        }
        Ok(rows)
    }
    fn apply(&self, page: Page, a: Action) -> Result<()> {
        let agy = self.provider == Provider::Agy;
        match a {
            Action::Add(name, target) => {
                let args = mcp_args(self.provider, &name, &target)?;
                self.cli(&args.iter().map(String::as_str).collect::<Vec<_>>())?;
            }
            Action::Install(name) => {
                if !name.split('@').all(valid) || name.matches('@').count() > 1 {
                    return Err("Use plugin or plugin@marketplace.");
                }
                self.cli(&["plugin", if agy { "install" } else { "add" }, &name])?;
            }
            Action::Upgrade if !agy => {
                self.cli(&["plugin", "marketplace", "upgrade"])?;
            }
            Action::Remove(name) if !name.starts_with('-') => {
                if page == Page::Plugins {
                    self.cli(&["plugin", if agy { "uninstall" } else { "remove" }, &name])?;
                } else {
                    self.cli(&["mcp", "remove", &name])?;
                }
            }
            Action::Login(name) if !agy && !name.starts_with('-') => {
                self.cli(&["mcp", "login", &name])?;
            }
            Action::Toggle(key, on) if agy && !key.starts_with('-') => {
                self.cli(&[
                    if page == Page::Plugins {
                        "plugin"
                    } else {
                        "mcp"
                    },
                    if on { "enable" } else { "disable" },
                    &key,
                ])?;
            }
            Action::Toggle(key, on) if !agy && page == Page::Skills => {
                self.rpc("skills/config/write", json!({"path":key,"enabled":on}))?;
            }
            Action::Toggle(key, on) if !agy && page == Page::Plugins && plugin_key(&key) => {
                self.rpc(
                    "config/value/write",
                    json!({
                        "keyPath":format!("plugins.{key}.enabled"),
                        "value":on,
                        "mergeStrategy":"upsert"
                    }),
                )?;
            }
            Action::Toggle(key, on) if !agy && page == Page::Mcp && valid(&key) => {
                self.rpc(
                    "config/value/write",
                    json!({
                        "keyPath":format!("mcp_servers.{key}.enabled"),
                        "value":on,
                        "mergeStrategy":"upsert"
                    }),
                )?;
            }
            Action::Reload if !agy => {}
            _ => return Err("This operation is unavailable for this provider."),
        }
        if !agy && page == Page::Mcp {
            self.rpc("config/mcpServer/reload", json!({}))
                .map_err(|_| "Configuration saved. Reopen the pane to reload MCP.")?;
        }
        Ok(())
    }
    fn plugins(&self) -> Result<Vec<Row>> {
        let agy = self.provider == Provider::Agy;
        let data = self.cli(if agy {
            &["plugin", "list", "--json"]
        } else {
            &["plugin", "list", "--json", "--available"]
        })?;
        let v: Value = serde_json::from_str(&data).map_err(|_| FAILED)?;
        let mut rows = Vec::new();
        for (list, installed) in [
            (if agy { &v } else { &v["installed"] }, true),
            (&v["available"], false),
        ] {
            for p in entries(list) {
                let name = field(p, "name");
                let market = p["marketplace"]
                    .as_str()
                    .or_else(|| p["marketplaceName"].as_str())
                    .unwrap_or_default();
                let key = if !agy && field(p, "id").contains('@') {
                    field(p, "id").to_owned()
                } else if !market.is_empty() {
                    format!("{name}@{market}")
                } else {
                    name.to_owned()
                };
                if name.is_empty() {
                    continue;
                }
                let enabled = p["enabled"] != false;
                let status = if !installed {
                    "Available"
                } else if enabled {
                    "Enabled"
                } else {
                    "Disabled"
                };
                let mut row = Row::new(&key, format!("{status}  {}", field(p, "version")));
                row.items = entries(&p["skills"])
                    .filter_map(|v| v.as_str().or_else(|| v["name"].as_str()))
                    .map(str::to_owned)
                    .collect();
                if installed {
                    if agy || plugin_key(&key) {
                        row.toggle(&key, enabled);
                    }
                    row.actions.push(("Remove", Action::Remove(key)));
                } else {
                    row.actions.push(("Install", Action::Install(key)));
                }
                rows.push(row);
            }
        }
        Ok(rows)
    }

    fn agents(&self) -> Result<Vec<Row>> {
        let mut rows = Vec::new();
        if self.provider == Provider::Agy {
            if self.in_pane {
                let mut r = Row::new("Default", "Antigravity CLI");
                r.actions.push(("Select", Action::Agent(String::new())));
                rows.push(r);
            }
            for line in self.cli(&["agents"])?.lines() {
                let mut parts = line.split_whitespace();
                let name = parts.next().unwrap_or_default().trim_end_matches(':');
                if !valid(name) || matches!(name, "NAME" | "Available" | "No" | "Name" | "Agents") {
                    continue;
                }
                let mut r = Row::new(name, parts.collect::<Vec<_>>().join(" "));
                if self.in_pane {
                    r.actions.push(("Select", Action::Agent(name.into())))
                }
                rows.push(r);
            }
        } else {
            for dir in [
                Some(self.cwd.join(".codex/agents")),
                codex_home().map(|d| d.join("agents")),
            ]
            .into_iter()
            .flatten()
            {
                for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                    let path = entry.path();
                    if path.extension().is_none_or(|s| s != "toml") {
                        continue;
                    }
                    let Some(name) = path
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .filter(|s| valid(s))
                    else {
                        continue;
                    };
                    let mut row = Row::new(name, "Custom subagent");
                    if self.in_pane {
                        row.actions.push((
                            "Mention",
                            Action::Insert(format!("Use the {name} subagent to"), None),
                        ))
                    }
                    row.actions.push(("Reveal", Action::Reveal(path)));
                    rows.push(row);
                }
            }
        }
        Ok(rows)
    }
    fn agy_skills(&self) -> Vec<Row> {
        let mut rows = Vec::new();
        for (name, desc) in &self.commands {
            if matches!(
                name.as_str(),
                "new" | "history" | "permissions" | "settings" | "tools"
            ) {
                continue;
            }
            let mut r = Row::new(name, desc);
            r.actions
                .push(("Use", Action::Insert(format!("/{name}"), None)));
            rows.push(r);
        }
        for dir in [
            Some(self.cwd.join(".agents/skills")),
            home().map(|p| p.join(".gemini/config/skills")),
            home().map(|p| p.join(".agents/skills")),
        ]
        .into_iter()
        .flatten()
        {
            for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                let path = entry.path().join("SKILL.md");
                let name = entry.file_name().to_string_lossy().into_owned();
                if !path.is_file() || rows.iter().any(|r| r.name == name) {
                    continue;
                }
                let mut r = Row::new(&name, "Local skill");
                r.actions.push(("Reveal", Action::Reveal(path)));
                rows.push(r);
            }
        }
        rows
    }
    fn agy_hooks(&self) -> Result<Vec<Row>> {
        let mut rows = Vec::new();
        for (label, path) in [
            ("Project", Some(self.cwd.join(".agents/hooks.json"))),
            (
                "Global",
                home().map(|p| p.join(".gemini/config/hooks.json")),
            ),
        ] {
            let Some(path) = path.filter(|p| p.is_file()) else {
                continue;
            };
            let mut r = Row::new(label, "hooks.json");
            if let Some(v) = std::fs::read(&path)
                .ok()
                .and_then(|s| serde_json::from_slice::<Value>(&s).ok())
            {
                if let Some(map) = v.get("hooks").unwrap_or(&v).as_object() {
                    r.items = map.keys().cloned().collect();
                }
            } else {
                r.detail = "Check JSON syntax and file access".into();
            }
            r.actions.push(("Reveal", Action::Reveal(path)));
            rows.push(r);
        }
        Ok(rows)
    }
    fn codex_rows(&self, page: Page) -> Result<Vec<Row>> {
        let (method, mut params) = match page {
            Page::Skills => ("skills/list", json!({"cwds":[self.cwd],"forceReload":true})),
            Page::Hooks => ("hooks/list", json!({"cwds":[self.cwd]})),
            Page::Apps => ("app/list", json!({"limit":100})),
            Page::Mcp => ("mcpServerStatus/list", json!({"limit":100,"detail":"full"})),
            _ => return Err(FAILED),
        };
        let mut rows = Vec::new();
        for _ in 0..20 {
            let data = self.rpc(method, params.clone())?;
            for item in entries(&data["data"]) {
                match page {
                    Page::Skills => {
                        for s in entries(&item["skills"]) {
                            let name = field(s, "name");
                            let path = field(s, "path");
                            let enabled = s["enabled"] == true;
                            let mut r = Row::new(
                                name,
                                if enabled {
                                    field(s, "description")
                                } else {
                                    "Disabled"
                                },
                            );
                            if enabled && self.in_pane {
                                r.actions.push((
                                    "Use",
                                    Action::Insert(
                                        format!("${name}"),
                                        Some(json!({"type":"skill","name":name,"path":path})),
                                    ),
                                ));
                            }
                            if Path::new(path).is_absolute() {
                                r.toggle(path, enabled);
                            }
                            rows.push(r);
                        }
                    }
                    Page::Hooks => {
                        for h in entries(&item["hooks"]) {
                            let mut r = Row::new(
                                field(h, "eventName"),
                                format!(
                                    "{} · {} · {}",
                                    field(h, "handlerType"),
                                    field(h, "trustStatus"),
                                    if h["enabled"] == true {
                                        "Enabled"
                                    } else {
                                        "Disabled"
                                    }
                                ),
                            );
                            let path = PathBuf::from(field(h, "sourcePath"));
                            if path.is_absolute() {
                                r.actions.push(("Reveal", Action::Reveal(path)))
                            }
                            rows.push(r);
                        }
                    }
                    Page::Apps => {
                        let name = field(item, "name");
                        let id = field(item, "id");
                        let accessible = item["isAccessible"] == true;
                        let enabled = item["isEnabled"] == true;
                        let mut r = Row::new(
                            name,
                            if !accessible {
                                "Connection required"
                            } else if enabled {
                                "Enabled"
                            } else {
                                "Disabled"
                            },
                        );
                        if accessible && enabled && self.in_pane {
                            let mention =
                                json!({"type":"mention","name":name,"path":format!("app://{id}")});
                            let token = format!("@{}", name.replace(' ', "-"));
                            r.actions
                                .push(("Use", Action::Insert(token, Some(mention))));
                        }
                        let url = field(item, "installUrl");
                        if url.starts_with("https://") {
                            r.actions.push(("Manage", Action::Connect(url.into())))
                        }
                        rows.push(r);
                    }
                    Page::Mcp => rows.push(codex_server(item)),
                    _ => {}
                }
            }
            let Some(next) = data["nextCursor"].as_str().filter(|s| !s.is_empty()) else {
                break;
            };
            if params["cursor"] == next {
                break;
            }
            params["cursor"] = json!(next);
        }
        Ok(rows)
    }
}
/// Show input shape without exposing arbitrary credentials, headers or command text.
pub(crate) fn tool_preview(args: Option<&Value>, output: Option<String>) -> Option<String> {
    let mut parts = Vec::new();
    if let Some(map) = args.and_then(Value::as_object).filter(|m| !m.is_empty()) {
        let fields = map
            .iter()
            .take(16)
            .map(|(k, v)| {
                let value = match v {
                    Value::Bool(b) => b.to_string(),
                    Value::Array(a) => format!("{} items", a.len()),
                    Value::Object(m) => format!("{} fields", m.len()),
                    Value::Number(n)
                        if matches!(k.as_str(), "limit" | "offset" | "count" | "page") =>
                    {
                        n.to_string()
                    }
                    _ => "•••".into(),
                };
                format!("{k} = {value}")
            })
            .collect::<Vec<_>>();
        parts.push(format!("Arguments\n{}", fields.join("\n")));
    }
    if let Some(output) = output {
        let lines = output
            .lines()
            .take(120)
            .map(|line| {
                let lower = line.to_ascii_lowercase();
                if [
                    "authorization",
                    "bearer ",
                    "password",
                    "token",
                    "api_key",
                    "apikey",
                    "api-key",
                    "secret",
                    "cookie",
                    "private key",
                    "sk-",
                ]
                .iter()
                .any(|key| lower.contains(key))
                {
                    "[redacted]"
                } else {
                    line
                }
            })
            .collect::<Vec<_>>();
        parts.push(format!("Result\n{}", lines.join("\n")));
    }
    (!parts.is_empty()).then(|| parts.join("\n\n"))
}
fn agy_servers(output: &str) -> Vec<Row> {
    output
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let (name, transport, status) = (fields.next()?, fields.next()?, fields.next()?);
            if !matches!(transport, "stdio" | "http" | "sse" | "https") {
                return None;
            }
            let mut row = Row::new(name, format!("{transport} · {status}"));
            row.toggle(name, status.eq_ignore_ascii_case("enabled"));
            row.actions.push(("Remove", Action::Remove(name.into())));
            Some(row)
        })
        .collect()
}
fn codex_server(v: &Value) -> Row {
    let name = field(v, "name");
    let status = field(v, "runtimeStatus");
    let tools = v["tools"].as_object();
    let mut row = Row::new(
        name,
        format!(
            "{} · {} tools · {}",
            if !v["toolsError"].is_null() {
                "Tool discovery failed"
            } else if status.is_empty() {
                "Configured"
            } else {
                status
            },
            tools.map_or(0, |t| t.len()),
            field(v, "authStatus")
        ),
    );
    if let Some(tools) = tools {
        row.items
            .extend(tools.keys().map(|k| format!("Tool · {k}")));
    }
    for list in ["resources", "resourceTemplates"] {
        row.items
            .extend(entries(&v[list]).map(|r| format!("Resource · {}", field(r, "name"))));
    }
    if status == "authenticationRequired"
        || matches!(field(v, "authStatus"), "notLoggedIn" | "oAuth" | "oauth")
    {
        row.actions.push(("Sign in", Action::Login(name.into())));
    }
    if v["pluginId"].is_null() {
        if valid(name) {
            row.toggle(name, status != "disabled");
        }
        row.actions.push(("Remove", Action::Remove(name.into())));
    }
    row
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tool_details_mask_untrusted_values() {
        let p = tool_preview(
            Some(&json!({"limit":3,"query":"SECRET"})),
            Some("Authorization: SECRET\ndone".into()),
        )
        .unwrap();
        assert!(!p.contains("SECRET"));
        assert!(p.contains("limit = 3"));
        assert!(p.contains("done"));
    }
    #[test]
    fn pane_servers_use_distinct_provider_formats() {
        let server = Server::parse("demo", r#"["node","tool.js"]"#).unwrap();
        assert_eq!(
            server.acp(),
            json!({"name":"demo","command":"node","args":["tool.js"],"env":[]})
        );
        assert_eq!(server.codex(), json!({"command":"node","args":["tool.js"]}));
        let http = Server::parse("remote", "https://example.org/mcp").unwrap();
        assert_eq!(http.acp()["type"], "http");
        assert!(http.codex().get("type").is_none());
    }
    #[test]
    fn plugin_keys_are_scoped_to_one_marketplace() {
        assert!(plugin_key("my-plugin@market"));
        assert!(!plugin_key("my-plugin@market.overrides"));
        assert!(!plugin_key("my-plugin@market@other"));
        assert!(!plugin_key("_default"));
    }
    #[test]
    fn server_commands_keep_argument_boundaries() {
        let args = mcp_args(Provider::Agy, "local", r#"["my program","--file","a b"]"#).unwrap();
        assert_eq!(
            args,
            ["mcp", "add", "local", "--", "my program", "--file", "a b"]
        );
        assert!(mcp_args(Provider::Codex, "--help", "https://example.org").is_err());
        assert!(mcp_args(Provider::Codex, "server", "https://example.org/?key=SECRET").is_err());
        assert_eq!(
            mcp_args(Provider::Codex, "docs", "https://example.org/mcp").unwrap()[3],
            "--url"
        );
    }
    #[test]
    fn catalog_never_includes_command_lines_or_resource_secrets() {
        let rows = agy_servers(
            "NAME TYPE STATUS COMMAND/URL\nlocal stdio enabled exe --token SECRET\nremote http disabled https://user:SECRET@example.org",
        );
        assert_eq!(rows.len(), 2);
        assert!(!format!("{rows:?}").contains("SECRET"));
        let row = codex_server(
            &json!({"name":"test","tools":{"search":{"description":"SECRET"}},"resources":[{"name":"notes","uri":"SECRET"}],"pluginId":"p","runtimeStatus":"connected"}),
        );
        assert_eq!(row.items, ["Tool · search", "Resource · notes"]);
        assert!(row.actions.is_empty());
    }
}
