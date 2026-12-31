//! A language-server client: the package `lsp` (decision 0043, LSP-0010; it was
//! `core/src/lsp/`), over the package API.
//!
//! - **Servers.** One per language and project root, started through the process choke
//!   point (principal `"lsp"`) the first time a buffer visiting a file of that language is
//!   current. Which server a buffer gets is its major mode's, in the setting
//!   `lsp-server-programs` (eglot's `eglot-server-programs`: pairs of modes and a command
//!   line, LSP-0011; the package's key is `server-programs`), which the owner sets from his
//!   init file; its
//!   programs are what the package may run (decision 0101). The defaults are the owner's
//!   servers (`helia lsp`, tinymist or typst-lsp, `lake serve`, rust-analyzer, nil) and a
//!   few common ones ([`DEFAULT_SERVER_PROGRAMS`]). [`Lsp::set_lsp_servers`] replaces them
//!   from Rust (tests, helia) until the setting is set again. A server that is not on
//!   `PATH` is reported once per language.
//! - **Off the editor's thread.** Reading, framing and parsing JSON, and writing, happen on
//!   the connection's own threads (the core's JSON-RPC client, [`Ed::rpc_connect`]); the
//!   editor queues messages and takes parsed ones in [`Ed::poll_background`]. Every request
//!   has a timeout.
//! - **Documents.** `didOpen` when attached, incremental `didChange` after each command from
//!   the buffer's edit journal (the core's [`Ed::journal_take`]), whatever made the edit (keys, Lisp,
//!   undo), `didSave` and `didClose`.
//! - **Diagnostics** become ranges of the buffer owned by `"lsp"` with the faces `"error"`,
//!   `"warning"`, `"info"` and `"hint"`; the message of the one at point is shown in the echo
//!   area when point arrives there; `M-g n` / `M-g p` move between them (next-error, which
//!   flycheck serves; its `C-c !` keys are not bound: the core leaves `C-c` to Lisp) and
//!   `M-g f` lists them in a picker with preview (consult-flymake).
//! - **Navigation**: `g d` (normal state) and `M-.` go to the definition, `M-?` lists the
//!   references in a picker with preview, `M-,` goes back (the core's `xref-go-back`,
//!   over the places this package remembers); `K` shows the hover text in the
//!   echo area.
//! - **Completion**: a completion function of the core's front end (company's, over
//!   `completion-at-point-functions`): asked after 0.2 s of no typing with at least two
//!   characters of a symbol before point, or at once with `C-M-i`, it sends
//!   `textDocument/completion` and offers the answer's candidates (kind, label, detail),
//!   which the core shows in a popup at point, narrows and inserts.
//! - `M-x lsp-rename`, `lsp-format-buffer`, `lsp-code-actions`, `lsp-restart`.
//!
//! On by default in an interactive session: `global-lsp-mode` (`(setopt global-lsp-mode #f)`
//! turns it off). Off in a noninteractive one (tests, benches), which turn it on with
//! [`Lsp::set_lsp`]. See docs/design/decisions/lsp.md.

mod functions;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use edom_api::completion::{Completion, CompletionCandidate, CompletionReply, CompletionTrigger};
use edom_api::evil::EVIL_NORMAL_LAYER;
use edom_api::here;
use edom_api::jsonrpc::{Endpoint, Framing, Rpc, RpcErrorKind, RpcEvent};
use edom_api::package::{event, service, Manifest, NativePackage, SettingKind, SettingSpec};
use edom_api::process::{Principal, ProcessCommand, ProcessErrorKind};
use edom_api::Command;
use edom_api::FilePlace as Place;
use edom_api::{
    char_pos, line_pos, AfterPrompt, Buffer, BufferId, Candidate, Ed, Effect, Invocation,
    JournalTake, LinePos, ModeLineJob, PopupKind, Prompt, TxnSource, Value, WireError,
    GLOBAL_LAYER,
};
use serde_json::Value as Json;
use url::Url;

/// Where the language server of a buffer is, for its mode line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LspStatus {
    /// Started, and `initialize` not answered yet.
    Starting,
    Ready,
    /// It exited or its pipe closed.
    Stopped,
}

/// The package's name, its principal's and its settings'.
/// At most this many messages of the servers, or this long, per poll (SEC-0103).
const POLL_MESSAGES: usize = 64;
const POLL_BUDGET: Duration = Duration::from_millis(8);

pub const PACKAGE: &str = "edom-lsp";

/// Who owns the diagnostics' ranges.
pub const LSP_OWNER: &str = "lsp";
/// Error kind of the client's failures.
pub const LSP_ERROR: &str = "lsp-error";
/// How long a request may wait for its answer.
pub const LSP_REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// How long `initialize` may take: servers index before they answer.
pub const LSP_INITIALIZE_TIMEOUT: Duration = Duration::from_secs(60);
/// At most this many candidates are kept.
const COMPLETION_MAX: usize = 200;
/// At most this many diagnostics are kept per file, each message at most this many
/// characters (spec R43).
const DIAGNOSTICS_MAX: usize = 10_000;
const DIAGNOSTIC_MESSAGE_MAX: usize = 4096;
/// At most this many pieces of work begun and not ended are kept per server (spec R45).
const PROGRESS_MAX: usize = 64;
/// A workspace edit may change at most this many files, with at most this many text edits
/// in all (spec R53).
const WORKSPACE_EDIT_FILES: usize = 1000;
const WORKSPACE_EDIT_EDITS: usize = 100_000;

/// A language server: for which files, how to start it, and where its projects start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LspServer {
    /// The name shown in messages (`"Typst"`). Empty for a server of the setting: the
    /// mode line's name of the first buffer's major mode is used.
    pub name: String,
    /// The LSP language identifier (`"typst"`), which also tells servers apart: one runs
    /// per language and root.
    pub language: String,
    /// The major modes it serves: a buffer whose mode is one of these or derives from one
    /// (`js-ts-mode` from `js-mode`) is its, as eglot matches `eglot-server-programs`.
    pub modes: Vec<LspMode>,
    /// File name extensions, without the dot: a buffer visiting such a file is its too,
    /// whatever its mode.
    pub extensions: Vec<String>,
    /// Command lines to try in order; the first whose program is found is run.
    pub commands: Vec<Vec<String>>,
    /// The nearest directory above the file that holds one of these is the project root;
    /// without one, the editor's project of the file.
    pub root_markers: Vec<String>,
}

impl LspServer {
    pub fn new(name: &str, language: &str, extensions: &[&str], commands: &[&[&str]]) -> Self {
        LspServer {
            name: name.to_owned(),
            language: language.to_owned(),
            extensions: extensions.iter().map(|e| (*e).to_owned()).collect(),
            modes: Vec::new(),
            commands: commands
                .iter()
                .map(|c| c.iter().map(|w| (*w).to_owned()).collect())
                .collect(),
            root_markers: Vec::new(),
        }
    }

    /// The same server, for buffers of these major modes (and the modes derived from them).
    pub fn modes(mut self, modes: &[&str]) -> Self {
        self.modes = modes
            .iter()
            .map(|m| LspMode {
                mode: (*m).to_owned(),
                language: language_id(m),
            })
            .collect();
        self
    }

    pub fn root_markers(mut self, markers: &[&str]) -> Self {
        self.root_markers = markers.iter().map(|m| (*m).to_owned()).collect();
        self
    }
}

/// A major mode a server serves, and the LSP language identifier of its documents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LspMode {
    pub mode: String,
    /// `textDocument.languageId`: eglot's `:language-id` where the entry gives one, else
    /// [`language_id`] of the mode.
    pub language: String,
}

/// The setting of servers, eglot's `eglot-server-programs`: `lsp-server-programs`.
pub const SERVER_PROGRAMS: &str = "server-programs";

/// `lsp-idle-server-timeout`: seconds a server may serve no buffer before it is stopped,
/// once more than [`IDLE_SERVERS_KEPT`] run; 0 keeps every server (spec/packages/lsp.md#R63).
pub const IDLE_SERVER_TIMEOUT: &str = "idle-server-timeout";

/// The default of [`IDLE_SERVER_TIMEOUT`]: ten minutes.
pub const DEFAULT_IDLE_SERVER_TIMEOUT: i64 = 600;

/// How many servers run before idle ones are stopped: a workspace of many crates would
/// otherwise keep a `rust-analyzer` of gigabytes for each crate visited once.
pub const IDLE_SERVERS_KEPT: usize = 8;

/// The servers to stop at `now`: of `running` servers, those idle (serving no buffer)
/// since longer than `timeout`, the longest idle first, until no more than `kept` run.
fn idle_servers_to_stop(
    idle: &[(ServerId, std::time::Instant)],
    running: usize,
    now: std::time::Instant,
    timeout: Duration,
    kept: usize,
) -> Vec<ServerId> {
    if timeout.is_zero() || running <= kept {
        return Vec::new();
    }
    let mut due: Vec<(std::time::Instant, ServerId)> = idle
        .iter()
        .filter(|(_, since)| now.saturating_duration_since(*since) >= timeout)
        .map(|(id, since)| (*since, *id))
        .collect();
    due.sort();
    due.into_iter()
        .take(running - kept)
        .map(|(_, id)| id)
        .collect()
}

/// A mode, or a mode with eglot's keywords: `js-mode`, `(js-mode :language-id "javascript")`.
const MODE_SPEC: SettingKind =
    SettingKind::Or(&[SettingKind::Str, SettingKind::ListOf(&SettingKind::Str)]);
/// A mode, or a list of them.
const MODES: SettingKind = SettingKind::Or(&[SettingKind::Str, SettingKind::ListOf(&MODE_SPEC)]);
/// A command line: a program and its arguments.
const COMMAND: SettingKind = SettingKind::Cons(
    &SettingKind::Program,
    &SettingKind::ListOf(&SettingKind::Str),
);
/// One command line, or one or more to try in order (eglot's `eglot-alternatives`).
const CONTACT: SettingKind = SettingKind::Or(&[
    COMMAND,
    SettingKind::Cons(&COMMAND, &SettingKind::ListOf(&COMMAND)),
]);
/// The kind of `lsp-server-programs`: a list of `(MODES . CONTACT)`.
pub const SERVER_PROGRAMS_KIND: SettingKind =
    SettingKind::ListOf(&SettingKind::Cons(&MODES, &CONTACT));

/// The default of `lsp-server-programs`: the modes of each server and the command lines to try
/// in order, the first entry whose modes a buffer's derives from winning. The owner's (the
/// first five) and a modest list of common servers, each started only if it is on `PATH`
/// (LSP-0011). `helia-mode` comes before `typst-ts-mode`, which it derives from.
pub const DEFAULT_SERVER_PROGRAMS: &[(&[&str], &[&[&str]])] = &[
    // helia-complete.el starts eglot with `helia lsp' in helia-mode buffers (HEL-0012).
    (&["helia-mode"], &[&["helia", "lsp"]]),
    (&["typst-ts-mode"], &[&["tinymist"], &["typst-lsp"]]),
    (&["lean4-mode"], &[&["lake", "serve"]]),
    (&["rust-mode"], &[&["rust-analyzer"]]),
    (&["nix-mode"], &[&["nil"]]),
    (
        &["js-mode", "typescript-ts-mode", "tsx-ts-mode"],
        &[&["typescript-language-server", "--stdio"]],
    ),
    (&["go-ts-mode"], &[&["gopls"]]),
    (&["c-mode", "c++-mode"], &[&["clangd"]]),
    (
        &["python-mode"],
        &[&["pyright-langserver", "--stdio"], &["pylsp"]],
    ),
    (
        &["html-mode"],
        &[&["vscode-html-language-server", "--stdio"]],
    ),
    (&["css-mode"], &[&["vscode-css-language-server", "--stdio"]]),
    (
        &["json-ts-mode"],
        &[&["vscode-json-language-server", "--stdio"]],
    ),
    (&["lua-ts-mode"], &[&["lua-language-server"]]),
    (&["zig-mode"], &[&["zls"]]),
    (
        &["haskell-mode"],
        &[&["haskell-language-server-wrapper", "--lsp"]],
    ),
    // AnTT, Anthropic's proof assistant (its edom package, edom-antt, has antt-mode).
    (&["antt-mode"], &[&["antt", "lsp"]]),
];

/// [`DEFAULT_SERVER_PROGRAMS`] as the setting keeps it, as the Lisp would send
/// `'((rust-mode "rust-analyzer") (typst-ts-mode ("tinymist") ("typst-lsp")) ...)`.
pub fn default_server_programs() -> Value {
    let words = |words: &[&str]| -> Vec<Value> {
        words.iter().map(|w| Value::Str((*w).to_owned())).collect()
    };
    Value::List(
        DEFAULT_SERVER_PROGRAMS
            .iter()
            .map(|(modes, commands)| {
                let modes = match modes {
                    [one] => Value::Str((*one).to_owned()),
                    _ => Value::List(words(modes)),
                };
                let mut entry = vec![modes];
                match commands {
                    [one] => entry.extend(words(one)),
                    _ => entry.extend(commands.iter().map(|c| Value::List(words(c)))),
                }
                Value::List(entry)
            })
            .collect(),
    )
}

/// The LSP language identifier of a mode's documents, where eglot's entry gives none: the
/// identifiers LSP defines for the modes edom has, else the mode's name without `-ts-mode`
/// or `-mode` (`go-ts-mode` is `go`), as eglot makes it.
pub fn language_id(mode: &str) -> String {
    let known = match mode {
        "js-mode" | "js-ts-mode" | "js-jsx-mode" | "javascript-mode" => "javascript",
        "typescript-mode" | "typescript-ts-mode" => "typescript",
        "tsx-ts-mode" => "typescriptreact",
        "c++-mode" | "c++-ts-mode" => "cpp",
        "lean4-mode" => "lean",
        "sh-mode" | "bash-ts-mode" => "shellscript",
        "emacs-lisp-mode" => "elisp",
        _ => {
            let base = mode.strip_suffix("-mode").unwrap_or(mode);
            return base.strip_suffix("-ts").unwrap_or(base).to_owned();
        }
    };
    known.to_owned()
}

/// Where a server's projects start, by its program: the nearest directory above the file
/// with one of these is its root (else the project of the file).
fn root_markers_of(program: &str) -> &'static [&'static str] {
    match program.rsplit('/').next().unwrap_or(program) {
        "rust-analyzer" => &["Cargo.toml"],
        "lake" => &["lakefile.lean", "lakefile.toml", "lean-toolchain"],
        "helia" => &["helia.toml", "forest.toml"],
        "gopls" => &["go.work", "go.mod"],
        "typescript-language-server" => &["tsconfig.json", "jsconfig.json", "package.json"],
        "clangd" => &["compile_commands.json", "compile_flags.txt", ".clangd"],
        "pyright-langserver" | "pylsp" => &["pyproject.toml", "setup.py", "setup.cfg"],
        "zls" => &["build.zig"],
        "haskell-language-server-wrapper" => &["hie.yaml", "cabal.project", "stack.yaml"],
        "lua-language-server" => &[".luarc.json"],
        "antt" => &["antt-project.json"],
        _ => &[],
    }
}

/// The servers a value of `lsp-server-programs` names, in its order. Entries that name no mode
/// or no command are left out (the setting's kind lets few through).
pub fn servers_from(value: &Value) -> Vec<LspServer> {
    let Value::List(entries) = value else {
        return Vec::new();
    };
    entries.iter().filter_map(server_of_entry).collect()
}

/// One entry: `(MODES . CONTACT)`.
fn server_of_entry(entry: &Value) -> Option<LspServer> {
    let Value::List(items) = entry else {
        return None;
    };
    let (modes, contact) = items.split_first()?;
    let modes = modes_of(modes);
    let commands: Vec<Vec<String>> = match contact.first()? {
        Value::Str(_) => vec![strings(contact)],
        _ => contact
            .iter()
            .filter_map(|c| match c {
                Value::List(words) => Some(strings(words)),
                _ => None,
            })
            .filter(|words| !words.is_empty())
            .collect(),
    };
    let first = modes.first()?;
    let program = commands.first()?.first()?.clone();
    Some(LspServer {
        name: String::new(),
        language: first.language.clone(),
        modes,
        extensions: Vec::new(),
        commands,
        root_markers: root_markers_of(&program)
            .iter()
            .map(|m| (*m).to_owned())
            .collect(),
    })
}

fn strings(values: &[Value]) -> Vec<String> {
    values
        .iter()
        .filter_map(|v| match v {
            Value::Str(s) => Some(s.clone()),
            _ => None,
        })
        .collect()
}

/// An entry's modes: `rust-mode`, `(js-mode typescript-ts-mode)`, `(js-mode :language-id
/// "javascript")`, or a list of those.
fn modes_of(value: &Value) -> Vec<LspMode> {
    let mut out: Vec<LspMode> = Vec::new();
    let items = match value {
        Value::Str(_) => std::slice::from_ref(value),
        Value::List(items) => items.as_slice(),
        _ => return out,
    };
    let mut words = items.iter();
    while let Some(item) = words.next() {
        match item {
            Value::Str(keyword) if keyword.starts_with(':') => {
                let value = words.next();
                if let (":language-id", Some(Value::Str(id)), Some(last)) =
                    (keyword.as_str(), value, out.last_mut())
                {
                    last.language = id.clone();
                }
            }
            Value::Str(mode) => out.push(LspMode {
                mode: mode.clone(),
                language: language_id(mode),
            }),
            Value::List(_) => out.extend(modes_of(item)),
            _ => {}
        }
    }
    out
}

/// What the trust question says would run in a project if `config`'s server started there.
fn trust_reason(config: &LspServer) -> String {
    let program = config
        .commands
        .first()
        .and_then(|words| words.first())
        .map_or("its language server", String::as_str);
    match config.language.as_str() {
        "rust" => format!("{program} would run its build scripts and proc macros"),
        "lean" => format!("{program} would run its lakefile"),
        _ => format!(
            "the {} language server ({program}) would start there",
            config.name
        ),
    }
}

/// The servers of the default of `lsp-server-programs` ([`DEFAULT_SERVER_PROGRAMS`]).
pub fn default_lsp_servers() -> Vec<LspServer> {
    servers_from(&default_server_programs())
}

pub use edom_api::diagnostics::{Diagnostic, Severity};

/// Work a language server reported with `$/progress` (rust-analyzer's indexing).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct LspProgress {
    /// What the work is: `Indexing`, `Roots Scanned`.
    pub title: String,
    /// How far it has come, as the server says it (`14/23 (core)`).
    pub message: Option<String>,
    /// How far it has come, from 0 to 100, when the server knows.
    pub percentage: Option<u8>,
}

/// Where a request was made: an answer that moves point or edits is applied only while
/// these still hold (R58, R60).
#[derive(Clone, Copy, PartialEq, Eq)]
struct Asked {
    buffer: BufferId,
    point: usize,
    version: i64,
}

enum Pending {
    Initialize,
    Definition(Asked),
    References(Asked),
    Hover,
    Completion { buffer: BufferId, start: usize },
    Rename { buffer: BufferId, version: i64 },
    Format { buffer: BufferId, version: i64 },
    CodeActions(Asked),
    Execute,
}

pub(crate) type ServerId = u64;

/// What waits for `initialize`'s answer, sent in order once it comes.
enum Queued {
    /// A notification or an answer to the server.
    Message(Json),
    Request {
        method: String,
        params: Json,
        pending: Pending,
    },
}

struct Server {
    conn: Rpc,
    name: String,
    /// The program that runs it (`rust-analyzer`), as the mode line names it.
    program: String,
    root: PathBuf,
    ready: bool,
    alive: bool,
    /// Sent once `initialize` has been answered, in order.
    queued: Vec<Queued>,
    capabilities: Json,
    /// Work it reported begun and not ended (`$/progress`), oldest first, by token.
    progress: Vec<(String, LspProgress)>,
}

impl Server {
    /// `textDocument/didChange` kind: 0 none, 1 whole text, 2 incremental.
    fn sync_kind(&self) -> i64 {
        let sync = &self.capabilities["textDocumentSync"];
        sync.as_i64()
            .or_else(|| sync["change"].as_i64())
            .unwrap_or(1)
    }

    fn has(&self, capability: &str) -> bool {
        let value = &self.capabilities[capability];
        !(value.is_null() || value.as_bool() == Some(false))
    }
}

struct Doc {
    server: ServerId,
    uri: String,
    version: i64,
}

/// The mode that turns the client on (decision 0135): Emacs's name for a mode on in every
/// buffer, `global-NAME-mode`.
pub const GLOBAL_MODE: &str = "global-lsp-mode";

/// The client's state in the editor.
pub(crate) struct LspState {
    config: Vec<LspServer>,
    next_server: ServerId,
    servers: HashMap<ServerId, Server>,
    by_root: HashMap<(String, PathBuf), ServerId>,
    docs: HashMap<BufferId, Doc>,
    /// Buffers that were looked at and have no server: not tried again.
    unserved: HashSet<BufferId>,
    /// Languages whose missing server was reported.
    told_missing: HashSet<String>,
    /// The requests sent, by server and the id its connection gave.
    pending: HashMap<(ServerId, u64), Pending>,
    /// The request that waits for the typing to pause, if any.
    later: Option<(ServerId, u64)>,
    /// What point was after the last command: (buffer, point, revision).
    last: Option<(BufferId, usize, u64)>,
    timeout: Duration,
    /// How long `initialize` may take ([`LSP_INITIALIZE_TIMEOUT`] unless set).
    initialize_timeout: Duration,
    /// Whether `global-lsp-mode` is on.
    on: bool,
    /// Buffers served whether or not `global-lsp-mode` is on ([`Lsp::lsp_ensure`]).
    ensured: HashSet<BufferId>,
    /// Since when each server has served no buffer.
    idle_since: HashMap<ServerId, std::time::Instant>,
}

impl Default for LspState {
    fn default() -> LspState {
        LspState {
            config: default_lsp_servers(),
            next_server: 0,
            servers: HashMap::new(),
            by_root: HashMap::new(),
            docs: HashMap::new(),
            unserved: HashSet::new(),
            told_missing: HashSet::new(),
            pending: HashMap::new(),
            later: None,
            last: None,
            timeout: LSP_REQUEST_TIMEOUT,
            initialize_timeout: LSP_INITIALIZE_TIMEOUT,
            on: false,
            ensured: HashSet::new(),
            idle_since: HashMap::new(),
        }
    }
}

impl LspState {
    /// Whether request `id` waits for an answer from `server`.
    fn waits_for(&self, server: ServerId, id: u64) -> bool {
        self.pending.contains_key(&(server, id))
    }
}

fn lsp_error(message: impl Into<String>) -> WireError {
    WireError::new(LSP_ERROR, message)
}

/// A language server's title (`Indexing`) as the mode line writes it: in lower case at the
/// start, as the rest of the line is.
fn lower_first(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_lowercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// At most this many characters of what a language server says it is at, and of its
/// title for the work.
const PROGRESS_MESSAGE_MAX: usize = 24;
const PROGRESS_TITLE_MAX: usize = 24;

/// At most `max` characters of `text`, line breaks and other control characters as spaces:
/// one line of the mode line.
fn one_line(text: &str, max: usize) -> String {
    edom_api::text::one_line(text).chars().take(max).collect()
}

/// The mode line's text for a server's work (spec R44): its title in lower case at the
/// start, then the percentage or the message, on one line of at most 49 characters.
fn job_text(progress: &LspProgress) -> String {
    let mut text = one_line(&lower_first(&progress.title), PROGRESS_TITLE_MAX);
    if let Some(percentage) = progress.percentage {
        text.push_str(&format!(" {}%", percentage.min(100)));
    } else if let Some(message) = &progress.message {
        text.push(' ');
        text.push_str(&one_line(message, PROGRESS_MESSAGE_MAX));
    }
    text.trim().to_owned()
}

/// The mode line's long job for `buffer`: its server's latest work (`$/progress`).
fn buffer_job(ed: &Ed, buffer: BufferId) -> Option<ModeLineJob> {
    let progress = ed.lsp_progress(buffer)?;
    Some(ModeLineJob {
        text: job_text(progress),
        fraction: progress.percentage.map(|p| u16::from(p.min(100)) * 10),
    })
}

/// `$/progress`'s `params` applied to a server's work begun and not ended (spec R45): a
/// `begin` adds the token's work as the latest (replacing one of the same token), dropping
/// the oldest past [`PROGRESS_MAX`]; `report` and `end` of a token not kept do nothing.
fn update_progress(progress: &mut Vec<(String, LspProgress)>, params: &Json) {
    let token = match &params["token"] {
        Json::String(token) => token.clone(),
        other => other.to_string(),
    };
    let value = &params["value"];
    let text = |key: &str| {
        value[key]
            .as_str()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_owned)
    };
    let percentage = value["percentage"]
        .as_u64()
        .map(|p| u8::try_from(p.min(100)).unwrap_or(100));
    match value["kind"].as_str() {
        Some("begin") => {
            progress.retain(|(t, _)| *t != token);
            if progress.len() >= PROGRESS_MAX {
                progress.remove(0);
            }
            let work = LspProgress {
                title: text("title").unwrap_or_default(),
                message: text("message"),
                percentage,
            };
            progress.push((token, work));
        }
        Some("report") => {
            if let Some((_, work)) = progress.iter_mut().find(|(t, _)| *t == token) {
                if let Some(message) = text("message") {
                    work.message = Some(message);
                }
                if percentage.is_some() {
                    work.percentage = percentage;
                }
            }
        }
        Some("end") => progress.retain(|(t, _)| *t != token),
        _ => {}
    }
}

/// A JSON object of `members`, in that order.
pub(crate) fn object<K: Into<String>>(members: impl IntoIterator<Item = (K, Json)>) -> Json {
    Json::Object(members.into_iter().map(|(k, v)| (k.into(), v)).collect())
}

fn notification(method: &str, params: Json) -> Json {
    object([
        ("jsonrpc", Json::from("2.0")),
        ("method", Json::from(method)),
        ("params", params),
    ])
}

fn position(at: LinePos) -> Json {
    object([
        ("line", Json::from(at.line)),
        ("character", Json::from(at.character)),
    ])
}

fn read_position(json: &Json) -> LinePos {
    let n = |key: &str| {
        json[key]
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .unwrap_or(0)
    };
    LinePos {
        line: n("line"),
        character: n("character"),
    }
}

/// The workspace folder of a server's root: its URI and its name, as `initialize` and
/// `workspace/workspaceFolders` give it.
fn workspace_folder(root: &Path) -> Json {
    let name = root.file_name().map_or_else(
        || root.display().to_string(),
        |n| n.to_string_lossy().into(),
    );
    object([
        ("uri", uri_of(root).map_or(Json::Null, Json::String)),
        ("name", Json::String(name)),
    ])
}

/// A text edit list's edits (`start`, `end`, new text, in characters, in the list's order)
/// in the order they are applied: from the last position to the first, so that earlier
/// positions stay valid. Edits that start at the same position are made one, their texts
/// in the list's order, as LSP orders inserts at one position. `None` if edits overlap
/// (spec R51): one starts, at another position, before another ends; one that starts
/// where another ends does not overlap it.
fn edit_order(mut spans: Vec<(usize, usize, String)>) -> Option<Vec<(usize, usize, String)>> {
    // Stable: edits at one position keep the list's order.
    spans.sort_by_key(|span| span.0);
    let mut groups: Vec<(usize, usize, String)> = Vec::new();
    for (start, end, text) in spans {
        match groups.last_mut() {
            Some(last) if last.0 == start => {
                last.1 = last.1.max(end);
                last.2.push_str(&text);
            }
            _ => groups.push((start, end, text)),
        }
    }
    if groups.windows(2).any(|pair| pair[0].1 > pair[1].0) {
        return None;
    }
    groups.reverse();
    Some(groups)
}

fn uri_of(path: &Path) -> Option<String> {
    Url::from_file_path(path).ok().map(String::from)
}

fn path_of(uri: &str) -> Option<PathBuf> {
    let path = Url::parse(uri).ok()?.to_file_path().ok()?;
    // A server's URI names a file, and `%2F..` decodes to a way out of its project
    // (SEC-0103): a path with `..` in it is no file of the server's.
    if path
        .components()
        .any(|part| matches!(part, std::path::Component::ParentDir))
    {
        return None;
    }
    Some(path)
}

/// The text of hover contents: a `MarkupContent`, a `MarkedString`, or a list of those.
fn hover_text(contents: &Json) -> String {
    let text = match contents {
        Json::String(s) => s.clone(),
        Json::Array(items) => items
            .iter()
            .map(hover_text)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        other => other["value"].as_str().unwrap_or_default().to_owned(),
    };
    // Code fences are markup, not content.
    text.lines()
        .filter(|line| !line.trim_start().starts_with("```"))
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_owned()
}

/// Plain text out of a snippet: `$1`, `${2:x}` (as `x`) and `$0` go.
fn unsnippet(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                if let Some(next) = chars.next() {
                    out.push(next);
                }
            }
            '$' if chars.peek().is_some_and(char::is_ascii_digit) => {
                while chars.peek().is_some_and(char::is_ascii_digit) {
                    chars.next();
                }
            }
            '$' if chars.peek() == Some(&'{') => {
                chars.next();
                while chars.peek().is_some_and(char::is_ascii_digit) {
                    chars.next();
                }
                if chars.peek() == Some(&':') {
                    chars.next();
                }
                let mut depth = 1;
                for c in chars.by_ref() {
                    match c {
                        '{' => depth += 1,
                        '}' => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        c => out.push(c),
                    }
                }
            }
            c => out.push(c),
        }
    }
    out
}

/// The candidates of a completion answer (`CompletionItem[]` or `CompletionList`), as R46
/// keeps them: items with a string label, ordered by (`sortText`, else the label; then the
/// label; then the answer's order), the first [`COMPLETION_MAX`]. Only the sort keys of
/// all of them are looked at, borrowed, the kept ones chosen in linear time; only those
/// are made into candidates (spec P5).
fn completion_items(result: &Json) -> Vec<CompletionCandidate> {
    let items = match result {
        Json::Array(items) => items.as_slice(),
        other => other["items"].as_array().map_or(&[][..], Vec::as_slice),
    };
    let mut keyed: Vec<(&str, &str, usize)> = items
        .iter()
        .enumerate()
        .filter_map(|(i, item)| {
            let label = item["label"].as_str()?;
            Some((item["sortText"].as_str().unwrap_or(label), label, i))
        })
        .collect();
    if keyed.len() > COMPLETION_MAX {
        keyed.select_nth_unstable(COMPLETION_MAX);
        keyed.truncate(COMPLETION_MAX);
    }
    keyed.sort_unstable();
    keyed
        .into_iter()
        .map(|(_, label, i)| {
            let item = &items[i];
            let filter = item["filterText"].as_str().unwrap_or(label).to_owned();
            let mut text = item["textEdit"]["newText"]
                .as_str()
                .or_else(|| item["insertText"].as_str())
                .unwrap_or(label)
                .to_owned();
            if item["insertTextFormat"].as_i64() == Some(2) {
                text = unsnippet(&text);
            }
            let detail = item["labelDetails"]["description"]
                .as_str()
                .or_else(|| item["detail"].as_str())
                .unwrap_or_default();
            let detail = detail.split_whitespace().collect::<Vec<_>>().join(" ");
            CompletionCandidate::new(label)
                .filter(filter)
                .insert(text)
                .kind(item["kind"].as_i64().and_then(PopupKind::from_lsp))
                .annotation(detail)
        })
        .collect()
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// The locations of a definition or references answer: `Location`, `Location[]` or
/// `LocationLink[]`, as (path, position).
fn locations(result: &Json) -> Vec<(PathBuf, LinePos)> {
    let one = |item: &Json| {
        let (uri, range) = if item["targetUri"].is_null() {
            (&item["uri"], &item["range"])
        } else {
            let selection = &item["targetSelectionRange"];
            let range = if selection.is_null() {
                &item["targetRange"]
            } else {
                selection
            };
            (&item["targetUri"], range)
        };
        let path = path_of(uri.as_str()?)?;
        Some((path, read_position(&range["start"])))
    };
    match result {
        Json::Array(items) => items.iter().filter_map(one).collect(),
        Json::Null => Vec::new(),
        item => one(item).into_iter().collect(),
    }
}

/// LSP's `DiagnosticSeverity`: 1 error (also when absent), 2 warning, 3 information, 4 hint.
fn severity(severity: Option<i64>) -> Severity {
    match severity {
        Some(2) => Severity::Warning,
        Some(3) => Severity::Info,
        Some(4) => Severity::Hint,
        _ => Severity::Error,
    }
}

/// What the package adds to the editor.
pub trait Lsp {
    /// Turn the language client on or off: `global-lsp-mode`. Off stops every server.
    fn set_lsp(&mut self, on: bool);
    fn lsp_enabled(&self) -> bool;
    /// Use `servers` from now on, for buffers not yet served. Ignored while the package is
    /// disabled.
    fn set_lsp_servers(&mut self, servers: Vec<LspServer>);
    fn lsp_servers(&self) -> &[LspServer];
    /// How long a request may wait for its answer ([`LSP_REQUEST_TIMEOUT`] unless set).
    fn set_lsp_timeout(&mut self, timeout: Duration);
    /// How long a server may take to answer `initialize` ([`LSP_INITIALIZE_TIMEOUT`]
    /// unless set), for servers started from now on.
    fn set_lsp_initialize_timeout(&mut self, timeout: Duration);
    /// Whether `buffer` is attached to a running server that has answered `initialize`.
    fn lsp_ready(&self, buffer: BufferId) -> bool;
    /// Whether `buffer` is attached to a server, ready or not.
    fn lsp_attached(&self, buffer: BufferId) -> bool;
    /// The name and root of the server `buffer` is attached to.
    fn lsp_server_of(&self, buffer: BufferId) -> Option<(&str, &Path)>;
    /// How many requests wait for an answer.
    fn lsp_pending(&self) -> usize;
    /// The program and state of the server `buffer` is attached to, for its mode line.
    fn lsp_server_status(&self, buffer: BufferId) -> Option<(&str, LspStatus)>;
    /// The programs of the servers running at or below `root`, in the order of their names.
    fn lsp_programs_under(&self, root: &std::path::Path) -> Vec<String>;
    /// The directory the server of `buffer` was started for (its workspace root).
    fn lsp_server_root(&self, buffer: BufferId) -> Option<&std::path::Path>;
    /// How many errors and how many warnings the server last published for `buffer`.
    /// Counted when they arrive, so asking costs a lookup.
    fn lsp_counts(&self, buffer: BufferId) -> (usize, usize);
    /// The latest work the server of `buffer` reported begun and not yet ended
    /// (`$/progress`), if any.
    fn lsp_progress(&self, buffer: BufferId) -> Option<&LspProgress>;
    /// The diagnostics of `buffer`, in order of position.
    fn diagnostics(&self, buffer: BufferId) -> Vec<Diagnostic>;
    /// Attach `buffer` to its language's server, starting the server if need be. Does
    /// nothing for a buffer that visits no file of a configured language.
    fn lsp_attach(&mut self, buffer: BufferId);
    /// Serve `buffer` with its language's server whether or not `global-lsp-mode` is on, as
    /// `eglot-ensure` in a mode hook does: attach it now (starting the server if need be)
    /// and keep it served, its changes sent, until it is killed. A package calls it for its
    /// own mode's buffers; other buffers are untouched. Nothing happens while the package
    /// is disabled, nor for a buffer of no configured language or an untrusted project
    /// (the trust question is the attach's, as for any buffer).
    fn lsp_ensure(&mut self, buffer: BufferId);
    /// Stop the server of the current buffer and start it again.
    fn lsp_restart(&mut self) -> Result<(), WireError>;
    /// Move point to the next diagnostic after it (`forward`) or the one before, wrapping.
    fn lsp_goto_diagnostic(&mut self, forward: bool) -> Result<(), WireError>;
    /// List the diagnostics of the current buffer in a picker with preview.
    fn lsp_list_diagnostics(&mut self) -> Result<(), WireError>;
    /// Ask for the definition of the symbol at point; the answer goes there or to a picker.
    fn lsp_find_definition(&mut self) -> Result<(), WireError>;
    /// Ask for the references of the symbol at point; they are listed in a picker.
    fn lsp_find_references(&mut self) -> Result<(), WireError>;
    /// Ask what the server says about point; it is shown in the echo area.
    fn lsp_hover(&mut self) -> Result<(), WireError>;
    /// Rename the symbol at point to `name` everywhere the server knows of.
    fn lsp_rename(&mut self, name: &str) -> Result<(), WireError>;
    /// Have the server format the current buffer.
    fn lsp_format_buffer(&mut self) -> Result<(), WireError>;
    /// Ask for the code actions at point; they are offered in the minibuffer.
    fn lsp_code_actions(&mut self) -> Result<(), WireError>;
}

impl Lsp for Ed<'_> {
    // ----- settings ------------------------------------------------------------------------

    fn set_lsp(&mut self, on: bool) {
        let _ = self.set_setting(GLOBAL_MODE, Value::Bool(on));
    }

    fn lsp_enabled(&self) -> bool {
        self.package_state::<LspState>().is_some_and(|s| s.on)
    }

    fn set_lsp_servers(&mut self, servers: Vec<LspServer>) {
        // Kept by the package's state, which another package must not make (and own)
        // while this one is disabled.
        if !self.package_enabled(PACKAGE) {
            return;
        }
        // A server runs only if the package may run its program (P-16, decision 0101): its
        // manifest's, or one the owner named in a setting that lends it to the package
        // (helia's `executable`). Giving servers grants nothing.
        lsp_mut(self).config = servers;
        lsp_mut(self).unserved.clear();
    }

    fn lsp_servers(&self) -> &[LspServer] {
        &lsp_ref(self).config
    }

    fn set_lsp_timeout(&mut self, timeout: Duration) {
        lsp_mut(self).timeout = timeout;
    }

    fn set_lsp_initialize_timeout(&mut self, timeout: Duration) {
        lsp_mut(self).initialize_timeout = timeout;
    }

    // ----- reading -------------------------------------------------------------------------

    fn lsp_ready(&self, buffer: BufferId) -> bool {
        lsp_ref(self)
            .docs
            .get(&buffer)
            .and_then(|doc| lsp_ref(self).servers.get(&doc.server))
            .is_some_and(|server| server.ready && server.alive)
    }

    fn lsp_attached(&self, buffer: BufferId) -> bool {
        lsp_ref(self).docs.contains_key(&buffer)
    }

    fn lsp_server_of(&self, buffer: BufferId) -> Option<(&str, &Path)> {
        let doc = lsp_ref(self).docs.get(&buffer)?;
        let server = lsp_ref(self).servers.get(&doc.server)?;
        Some((&server.name, &server.root))
    }

    fn lsp_pending(&self) -> usize {
        let state = lsp_ref(self);
        let queued = state.servers.values().flat_map(|s| &s.queued);
        state.pending.len()
            + queued
                .filter(|q| matches!(q, Queued::Request { .. }))
                .count()
    }

    fn lsp_server_status(&self, buffer: BufferId) -> Option<(&str, LspStatus)> {
        let doc = lsp_ref(self).docs.get(&buffer)?;
        let server = lsp_ref(self).servers.get(&doc.server)?;
        let status = match (server.alive, server.ready) {
            (false, _) => LspStatus::Stopped,
            (true, false) => LspStatus::Starting,
            (true, true) => LspStatus::Ready,
        };
        Some((&server.program, status))
    }

    fn lsp_programs_under(&self, root: &std::path::Path) -> Vec<String> {
        let mut programs: Vec<String> = lsp_ref(self)
            .servers
            .values()
            .filter(|server| server.alive && server.root.starts_with(root))
            .map(|server| server.program.clone())
            .collect();
        programs.sort();
        programs.dedup();
        programs
    }

    fn lsp_server_root(&self, buffer: BufferId) -> Option<&std::path::Path> {
        let doc = lsp_ref(self).docs.get(&buffer)?;
        Some(&lsp_ref(self).servers.get(&doc.server)?.root)
    }

    fn lsp_counts(&self, buffer: BufferId) -> (usize, usize) {
        self.diagnostic_counts(buffer, LSP_OWNER)
    }

    fn lsp_progress(&self, buffer: BufferId) -> Option<&LspProgress> {
        let doc = lsp_ref(self).docs.get(&buffer)?;
        let server = lsp_ref(self).servers.get(&doc.server)?;
        if !server.alive {
            return None;
        }
        server.progress.last().map(|(_, progress)| progress)
    }

    fn diagnostics(&self, buffer: BufferId) -> Vec<Diagnostic> {
        self.diagnostics_of(buffer, LSP_OWNER)
    }

    fn lsp_ensure(&mut self, buffer: BufferId) {
        if !self.package_enabled(PACKAGE) {
            return;
        }
        lsp_mut(self).ensured.insert(buffer);
        self.lsp_attach(buffer);
    }

    fn lsp_attach(&mut self, buffer: BufferId) {
        if !lsp_serves(self, buffer)
            || lsp_ref(self).docs.contains_key(&buffer)
            || lsp_ref(self).unserved.contains(&buffer)
        {
            return;
        }
        // Remote control opened it and the owner has not acted in it yet: a server runs the
        // project's code, so it starts once he does (the next command's attach), not for
        // the client (SEC-0104). Not marked unserved: it is tried again then.
        if self.remote_control_holds(buffer) {
            return;
        }
        let Some(path) = self.buffer_file(buffer).map(Path::to_owned) else {
            lsp_mut(self).unserved.insert(buffer);
            return;
        };
        let (Some((mut config, language)), Some(uri)) =
            (lsp_config_for(self, buffer, &path), uri_of(&path))
        else {
            lsp_mut(self).unserved.insert(buffer);
            return;
        };
        if config.name.is_empty() {
            config.name = self.buffer_mode_name(buffer).to_owned();
        }
        let root = lsp_root(self, &config, &path);
        let key = (config.language.clone(), root.clone());
        if !lsp_ref(self).by_root.contains_key(&key) {
            // No server program on the PATH and no project environment that could add one
            // (direnv's `.envrc`): nothing would start, so the trust question is not asked
            // for it (LSP-0012). A default entry for a server that is not installed stays
            // silent.
            let access = self.processes().clone();
            let found: Vec<Option<bool>> = config
                .commands
                .iter()
                .filter_map(|words| words.first())
                .map(|program| access.installed(&ProcessCommand::new(program.clone())))
                .collect();
            let absent = !found.is_empty() && found.iter().all(|f| *f == Some(false));
            let env_may_add = root
                .ancestors()
                .any(|dir| self.files().metadata(&dir.join(".envrc")).is_ok());
            // In a trusted directory the missing server is reported, as before.
            if absent && !env_may_add && !self.is_trusted(&root) {
                lsp_mut(self).unserved.insert(buffer);
                return;
            }
            // A language server runs the project's code (build scripts, proc macros, a
            // lakefile): nothing starts in a directory the owner has not trusted. Asked once;
            // trusting it attaches the buffer again (SEC-0002).
            if !self.trusted_or_ask(&root, &trust_reason(&config)) {
                lsp_mut(self).unserved.insert(buffer);
                return;
            }
            // The server may be in the project's environment (direnv): wait for that, and
            // try again after each command and when it is there.
            self.prepare_project_env(&root);
            if self.project_env_loading(&root) {
                return;
            }
        }
        let server = match lsp_ref(self).by_root.get(&key) {
            Some(server) => *server,
            None => match lsp_start_server(self, &config, &root) {
                Some(server) => {
                    lsp_mut(self).by_root.insert(key, server);
                    server
                }
                None => {
                    lsp_mut(self).unserved.insert(buffer);
                    return;
                }
            },
        };
        self.journal_start(buffer);
        let _ = self.journal_take(buffer);
        let text = self.buffer(buffer).map(Buffer::text).unwrap_or_default();
        lsp_send(
            self,
            server,
            notification(
                "textDocument/didOpen",
                object([(
                    "textDocument",
                    object([
                        ("uri", Json::from(uri.clone())),
                        ("languageId", Json::from(language)),
                        ("version", Json::from(1)),
                        ("text", Json::String(text)),
                    ]),
                )]),
            ),
        );
        lsp_mut(self).docs.insert(
            buffer,
            Doc {
                server,
                uri,
                version: 1,
            },
        );
    }

    fn lsp_restart(&mut self) -> Result<(), WireError> {
        let buffer = self.current_buffer();
        let server = lsp_ref(self)
            .docs
            .get(&buffer)
            .map(|doc| doc.server)
            .ok_or_else(|| lsp_error("No language server for this buffer"))?;
        lsp_stop_server(self, server);
        lsp_mut(self).unserved.remove(&buffer);
        self.lsp_attach(buffer);
        Ok(())
    }

    fn lsp_goto_diagnostic(&mut self, forward: bool) -> Result<(), WireError> {
        let buffer = self.current_buffer();
        let point = self.buf(buffer)?.point();
        let target = self
            .next_diagnostic(buffer, LSP_OWNER, point, forward)
            .ok_or_else(|| lsp_error("No diagnostics in this buffer"))?;
        self.set_point(buffer, target.start)?;
        self.set_message(target.message);
        Ok(())
    }

    fn lsp_list_diagnostics(&mut self) -> Result<(), WireError> {
        let buffer = self.current_buffer();
        let path = self
            .buffer_file(buffer)
            .map(Path::to_owned)
            .ok_or_else(|| lsp_error("This buffer visits no file"))?;
        let rope = self.buf(buffer)?.rope().clone();
        let all = self.diagnostics(buffer);
        if all.is_empty() {
            return Err(lsp_error("No diagnostics in this buffer"));
        }
        let mut places = Vec::new();
        let mut notes = Vec::new();
        for d in all {
            places.push((path.clone(), line_pos(&rope, d.start)));
            notes.push(format!("{}: {}", d.severity.name(), d.message));
        }
        lsp_pick_places(self, "Diagnostics: ", places, notes);
        Ok(())
    }

    fn lsp_find_definition(&mut self) -> Result<(), WireError> {
        let buffer = self.current_buffer();
        let asked = lsp_asked(self, buffer);
        lsp_request(
            self,
            buffer,
            "textDocument/definition",
            object::<&str>([]),
            true,
            Pending::Definition(asked),
        )
    }

    fn lsp_find_references(&mut self) -> Result<(), WireError> {
        let buffer = self.current_buffer();
        let asked = lsp_asked(self, buffer);
        let params = object([(
            "context",
            object([("includeDeclaration", Json::Bool(true))]),
        )]);
        lsp_request(
            self,
            buffer,
            "textDocument/references",
            params,
            true,
            Pending::References(asked),
        )
    }

    fn lsp_hover(&mut self) -> Result<(), WireError> {
        let buffer = self.current_buffer();
        lsp_request(
            self,
            buffer,
            "textDocument/hover",
            object::<&str>([]),
            true,
            Pending::Hover,
        )
    }

    fn lsp_rename(&mut self, name: &str) -> Result<(), WireError> {
        if name.is_empty() {
            return Err(lsp_error("No new name given"));
        }
        let buffer = self.current_buffer();
        // The answer is applied only to the text it was computed for (spec R48).
        lsp_sync(self);
        let version = lsp_ref(self).docs.get(&buffer).map_or(0, |d| d.version);
        let params = object([("newName", Json::from(name))]);
        lsp_request(
            self,
            buffer,
            "textDocument/rename",
            params,
            true,
            Pending::Rename { buffer, version },
        )
    }

    fn lsp_format_buffer(&mut self) -> Result<(), WireError> {
        let buffer = self.current_buffer();
        lsp_sync(self);
        let version = lsp_ref(self).docs.get(&buffer).map_or(0, |d| d.version);
        let params = object([(
            "options",
            object([
                ("tabSize", Json::from(4)),
                ("insertSpaces", Json::Bool(true)),
            ]),
        )]);
        lsp_request(
            self,
            buffer,
            "textDocument/formatting",
            params,
            false,
            Pending::Format { buffer, version },
        )
    }

    fn lsp_code_actions(&mut self) -> Result<(), WireError> {
        let buffer = self.current_buffer();
        let leaf = self.buf(buffer)?;
        let at = position(line_pos(leaf.rope(), leaf.point()));
        let point = leaf.point();
        let diagnostics: Vec<Json> = self
            .diagnostics(buffer)
            .into_iter()
            .filter(|d| d.start <= point && point <= d.end)
            .map(|d| object([("message", Json::String(d.message))]))
            .collect();
        let params = object([
            ("range", object([("start", at.clone()), ("end", at)])),
            (
                "context",
                object([("diagnostics", Json::Array(diagnostics))]),
            ),
        ]);
        let asked = lsp_asked(self, buffer);
        lsp_request(
            self,
            buffer,
            "textDocument/codeAction",
            params,
            false,
            Pending::CodeActions(asked),
        )
    }
}

fn client_capabilities() -> Json {
    let kinds = Json::Array(
        [
            "",
            "quickfix",
            "refactor",
            "refactor.extract",
            "refactor.inline",
            "refactor.rewrite",
            "source",
            "source.organizeImports",
        ]
        .iter()
        .map(|k| Json::from(*k))
        .collect(),
    );
    object([
        (
            "general",
            object([("positionEncodings", Json::Array(vec![Json::from("utf-16")]))]),
        ),
        (
            "workspace",
            object([
                ("applyEdit", Json::Bool(true)),
                ("configuration", Json::Bool(true)),
                ("workspaceFolders", Json::Bool(true)),
            ]),
        ),
        (
            "textDocument",
            object([
                ("synchronization", object([("didSave", Json::Bool(true))])),
                (
                    "completion",
                    object([(
                        "completionItem",
                        object([("snippetSupport", Json::Bool(false))]),
                    )]),
                ),
                (
                    "hover",
                    object([(
                        "contentFormat",
                        Json::Array(vec![Json::from("plaintext"), Json::from("markdown")]),
                    )]),
                ),
                ("definition", object([("linkSupport", Json::Bool(true))])),
                ("references", object::<&str>([])),
                ("rename", object::<&str>([])),
                ("formatting", object::<&str>([])),
                (
                    "codeAction",
                    object([(
                        "codeActionLiteralSupport",
                        object([("codeActionKind", object([("valueSet", kinds)]))]),
                    )]),
                ),
                ("publishDiagnostics", object::<&str>([])),
            ]),
        ),
    ])
}

/// Evil's keys for the client: `g d` (evil-goto-definition, which goes through xref) and
/// `K` (evil-lookup; here the hover). Called when evil is installed.
fn bind_evil(ed: &mut Ed) {
    ed.keys(
        EVIL_NORMAL_LAYER,
        &[("g d", "lsp-find-definition"), ("K", "lsp-hover")],
    )
    .expect("evil bindings are valid");
}

fn string_arg(inv: &Invocation) -> Option<String> {
    match inv.args.first() {
        Some(Value::Str(s)) => Some(s.clone()),
        _ => None,
    }
}

/// The package `lsp`, for [`Ed::register_package`] (decision 0039). Its programs are
/// those its setting `lsp-server-programs` names as the owner set it (or its default), and
/// those settings of other packages lend it (helia's `executable`, decision 0101);
/// [`Lsp::set_lsp_servers`] grants nothing.
pub fn package() -> NativePackage {
    NativePackage {
        manifest: || {
            let mut m = Manifest::new(
                PACKAGE,
                env!("CARGO_PKG_VERSION"),
                "Language servers: diagnostics, definitions, completion (eglot, lsp-mode)",
            );
            // The files of the projects its servers serve.
            m = m.power(edom_api::package::Power::file(
                "/",
                edom_api::package::Access::Read,
            ));
            m = m.power(edom_api::package::Power::service("buffer-job"));
            // Named edom-lsp since decision 0182; the old name works for one version.
            m.formerly = Some("lsp");
            // lsp-mode's command names, and eglot's model, setting and functions
            // (spec/packages/lsp.md, "The namesakes"): it stands in for both.
            m.provides = vec![
                // The upstream functions it defines (edom decision 0197).
                edom_api::package::Feature::new("lsp-mode").functions(&["lsp-workspace-root"]),
                edom_api::package::Feature::new("eglot")
                    .settings(&[("eglot-server-programs", "edom-lsp-server-programs")])
                    .functions(&["eglot-current-server", "eglot-managed-p"]),
            ];
            m.settings = vec![
                SettingSpec::new(
                    SERVER_PROGRAMS,
                    SERVER_PROGRAMS_KIND,
                    default_server_programs(),
                    "Which language server a buffer gets, by its major mode, as eglot's \
                     eglot-server-programs: a list of (MODES . CONTACT), the first entry \
                     whose modes the buffer's mode is or derives from winning. MODES is a \
                     mode or a list of them, each possibly (MODE :language-id \"id\"); \
                     CONTACT is a command line, (\"gopls\") or (\"pyright-langserver\" \
                     \"--stdio\"), or a list of command lines to try in order, the first \
                     whose program is on PATH running. The programs named are what the \
                     package may run, so only the owner sets it (decision 0101), as \
                     (add-to-list 'lsp-server-programs '(zig-mode \"zls\")).",
                ),
                SettingSpec::new(
                    IDLE_SERVER_TIMEOUT,
                    SettingKind::Int,
                    Value::Int(DEFAULT_IDLE_SERVER_TIMEOUT),
                    "Seconds a language server may serve no buffer before it is stopped, once \
                     more than 8 servers run (lsp-idle-server-timeout); 0 keeps every server \
                     until lsp-stop or quitting. A buffer that needs it again starts it again.",
                ),
            ];
            m
        },
        enable,
        // The servers stop with the package (its state is dropped); their diagnostics go.
        disable: Some(lsp_stop_all),
        // Turned off, the servers stop; new servers serve the buffers not yet served.
        on_set: Some(|ed, key| {
            if key == SERVER_PROGRAMS {
                lsp_servers_changed(ed);
            }
            Ok(())
        }),
    }
}

fn enable(ed: &mut Ed) -> Result<(), WireError> {
    // On in the owner's session, where `(setopt global-lsp-mode #f)` may turn it off;
    // tests and benches turn it on when they want servers (decision 0151).
    ed.set_package_state(LspState {
        on: !ed.noninteractive(),
        ..LspState::default()
    });
    ed.define_mode(
        edom_api::Mode::new(
            GLOBAL_MODE,
            "Start language servers for the files opened, as eglot-ensure in every buffer. On \
             in the owner's session, off in tests and benches (noninteractive).",
            here!(),
        )
        .global_state(
            |ed| ed.lsp_enabled(),
            |ed, on| {
                lsp_mut(ed).on = on;
                if !on {
                    lsp_stop_all(ed);
                }
                Ok(())
            },
        )
        .effect(Effect::External),
    )?;
    lsp_servers_changed(ed);
    ed.add_hook::<event::PostCommand>(lsp_after_command)?;
    ed.add_hook::<event::AfterLispBatch>(lsp_after_command)?;
    ed.add_hook::<event::BackgroundPoll>(lsp_poll)?;
    ed.add_hook::<event::KillBuffer>(lsp_forget)?;
    // A project's environment (envrc's, from direnv): the servers started in the old one
    // are named with the way to restart them, and a buffer whose server waited for one
    // is tried again (decision 0179).
    ed.add_hook::<event::ProjectEnvChanged>(|ed, root| {
        let servers = ed.lsp_programs_under(root);
        if !servers.is_empty() {
            ed.set_message(format!(
                "environment changed: restart {}? (lsp-restart)",
                servers.join(", ")
            ));
        }
    })?;
    ed.add_hook::<event::ProjectEnvReady>(|ed| {
        let current = ed.current_buffer();
        ed.lsp_attach(current);
    })?;
    ed.add_hook::<event::FindFile>(|ed, buffer| ed.lsp_attach(buffer))?;
    ed.add_hook::<event::RenameFile>(lsp_file_moved)?;
    ed.add_hook::<event::AfterSave>(lsp_did_save)?;
    ed.add_hook::<event::TrustChanged>(lsp_trust_changed)?;
    // A buffer given another mode may have a server now (M-x go-ts-mode in a scratch file).
    ed.add_hook::<event::AfterChangeMajorMode>(|ed, buffer| {
        lsp_mut(ed).unserved.remove(&buffer);
    })?;
    bind_evil(ed);
    ed.provide::<service::BufferJob>(buffer_job)?;
    // The mode line (decision 0150): the errors and warnings, kept until late in a narrow
    // window, and the server (`…` while it starts, `!` once it stopped).
    ed.define_mode_line_segment(
        "lsp-diagnostics",
        edom_api::mode_line::SegmentPlace::Right,
        0,
        110,
        diagnostics_segment,
    );
    ed.define_mode_line_segment(
        "lsp",
        edom_api::mode_line::SegmentPlace::Right,
        40,
        40,
        server_segment,
    );
    install(ed);
    functions::define(ed)
}

/// The errors and the warnings of a buffer, as `● 2` and `▲ 1`; a click lists them.
fn diagnostics_segment(ed: &Ed<'_>, buffer: BufferId) -> Vec<edom_api::mode_line::SegmentText> {
    use edom_api::mode_line::SegmentText;
    let (errors, warnings) = ed.lsp_counts(buffer);
    let mut out = Vec::new();
    for (count, mark, face) in [
        (errors, '\u{25CF}', "mode-line-error"),
        (warnings, '\u{25B2}', "mode-line-warning"),
    ] {
        if count > 0 {
            out.push(
                SegmentText::new(format!("{mark} {count}"))
                    .face(face)
                    .command("lsp-diagnostics"),
            );
        }
    }
    out
}

/// The server of a buffer: its program, `…` after it while it starts and `!` once it
/// stopped; a click describes the session, or restarts a server that stopped.
fn server_segment(ed: &Ed<'_>, buffer: BufferId) -> Vec<edom_api::mode_line::SegmentText> {
    let Some((program, status)) = ed.lsp_server_status(buffer) else {
        return Vec::new();
    };
    let (mark, command) = match status {
        LspStatus::Starting => ("\u{2026}", "lsp-describe-session"),
        LspStatus::Ready => ("", "lsp-describe-session"),
        LspStatus::Stopped => ("!", "lsp-restart"),
    };
    let program = program.replace('\n', "\u{23ce}");
    vec![edom_api::mode_line::SegmentText::new(format!("{program}{mark}")).command(command)]
}

fn install(ed: &mut Ed) {
    use Effect::{External, Local, Pure};
    // Completion's front end, its keys and its popup are the core's (S12).
    ed.add_completion_function(PACKAGE, lsp_complete, Some(lsp_drop_later), None);

    ed.define_command(
        Command::new(
            "lsp-describe-session",
            Pure,
            "Say in the echo area which language server this buffer is attached to, where it \
             runs and whether it is ready. lsp-restart starts it again.",
            here!(),
        )
        .run(|ed, inv| {
            let Some((program, status)) = ed.lsp_server_status(inv.buffer) else {
                ed.set_message("No language server for this buffer");
                return Ok(());
            };
            let status = match status {
                LspStatus::Starting => "is starting",
                LspStatus::Ready => "is ready",
                LspStatus::Stopped => "has stopped",
            };
            let root = ed
                .lsp_server_root(inv.buffer)
                .map(|root| format!(" in {}", ed.abbreviate_path(root)))
                .unwrap_or_default();
            ed.set_message(format!(
                "{program} {status}{root}. lsp-restart starts it again."
            ));
            Ok(())
        }),
    );

    ed.define_command(
        Command::new(
            "lsp-find-definition",
            External,
            "Go to the definition of the symbol at point, as the buffer's language server finds \
             it (xref-find-definitions). Several definitions are listed in a picker with preview. \
             M-, goes back.",
            here!(),
        )
        .keys(&[(GLOBAL_LAYER, "M-.")])
        .run(|ed, _| ed.lsp_find_definition()),
    );
    ed.define_command(
        Command::new(
            "lsp-find-references",
            External,
            "List the references to the symbol at point in a picker with preview \
             (xref-find-references).",
            here!(),
        )
        .keys(&[(GLOBAL_LAYER, "M-?")])
        .run(|ed, _| ed.lsp_find_references()),
    );
    ed.define_command(
        Command::new(
            "lsp-hover",
            External,
            "Show what the language server says about the symbol at point in the echo area.",
            here!(),
        )
        .run(|ed, _| ed.lsp_hover()),
    );
    ed.define_command(
        Command::new(
            "lsp-diagnostics",
            Local,
            "List the language server's diagnostics of this buffer in a picker; moving through \
             them shows each in the window (consult-flymake, flycheck-list-errors).",
            here!(),
        )
        .keys(&[(GLOBAL_LAYER, "M-g f")])
        .run(|ed, _| ed.lsp_list_diagnostics()),
    );
    // `M-g n` and `M-g p` are the core's next-error, which moves through these first.
    ed.define_command(
        Command::new(
            "lsp-next-diagnostic",
            Local,
            "Move point to the language server's next diagnostic and show its message \
             (flycheck-next-error).",
            here!(),
        )
        .run(|ed, _| ed.lsp_goto_diagnostic(true)),
    );
    ed.define_command(
        Command::new(
            "lsp-previous-diagnostic",
            Local,
            "Move point to the language server's previous diagnostic and show its message \
             (flycheck-previous-error).",
            here!(),
        )
        .run(|ed, _| ed.lsp_goto_diagnostic(false)),
    );
    ed.define_command(
        Command::new(
            "lsp-rename",
            External,
            "Rename the symbol at point everywhere the language server knows of. Reads the new \
             name in the minibuffer. Files no buffer visits are visited and left unsaved.",
            here!(),
        )
        .run(|ed, inv| match string_arg(inv) {
            Some(name) => ed.lsp_rename(&name),
            None => {
                let buffer = ed.current_buffer();
                let (start, n) = lsp_symbol_before_point(ed, buffer).unwrap_or((0, 0));
                let leaf = ed.buf(buffer)?;
                let mut end = leaf.point();
                while leaf.char_at(end).is_some_and(is_word) {
                    end += 1;
                }
                let old = leaf
                    .substring(start, end.max(start + n))
                    .unwrap_or_default();
                ed.prompt(
                    Prompt::call(format!("Rename {old} to: "), |ed, answer| {
                        ed.lsp_rename(answer).map(|()| AfterPrompt::Done)
                    })
                    .initial_input(old),
                )
            }
        }),
    );
    ed.define_command(
        Command::new(
            "lsp-format-buffer",
            External,
            "Have the language server format this buffer; the changes are one undo step.",
            here!(),
        )
        .run(|ed, _| ed.lsp_format_buffer()),
    );
    ed.define_command(
        Command::new(
            "lsp-code-actions",
            External,
            "Ask the language server what it can do at point, and choose in the minibuffer.",
            here!(),
        )
        .run(|ed, _| ed.lsp_code_actions()),
    );
    ed.define_command(
        Command::new(
            "lsp-restart",
            External,
            "Stop the language server of this buffer and start it again.",
            here!(),
        )
        .run(|ed, _| ed.lsp_restart()),
    );
}

fn lsp_mut<'e>(ed: &'e mut Ed<'_>) -> &'e mut LspState {
    ed.package_state_or_default::<LspState>()
}

fn lsp_ref<'e>(ed: &'e Ed<'_>) -> &'e LspState {
    static NONE: std::sync::OnceLock<LspState> = std::sync::OnceLock::new();
    ed.package_state::<LspState>()
        .unwrap_or_else(|| NONE.get_or_init(LspState::default))
}

/// The server for `buffer`, which visits `path`, and the language identifier of its
/// document: the first whose modes the buffer's major mode is or derives from, or whose
/// extensions the file has.
pub(crate) fn lsp_config_for(
    ed: &Ed,
    buffer: BufferId,
    path: &Path,
) -> Option<(LspServer, String)> {
    let extension = path.extension().and_then(|e| e.to_str());
    lsp_ref(ed).config.iter().find_map(|server| {
        if let Some(mode) = server
            .modes
            .iter()
            .find(|m| ed.derived_mode_p(buffer, &m.mode))
        {
            return Some((server.clone(), mode.language.clone()));
        }
        let by_extension = extension.is_some_and(|x| server.extensions.iter().any(|e| e == x));
        by_extension.then(|| (server.clone(), server.language.clone()))
    })
}

/// Read the servers from the setting `lsp-server-programs` again.
pub(crate) fn lsp_servers_changed(ed: &mut Ed) {
    let value = ed
        .setting_value(&format!("{PACKAGE}-{SERVER_PROGRAMS}"))
        .unwrap_or_else(default_server_programs);
    lsp_mut(ed).config = servers_from(&value);
    lsp_mut(ed).unserved.clear();
}

pub(crate) fn lsp_root(ed: &Ed, config: &LspServer, path: &Path) -> PathBuf {
    let dir = path.parent().unwrap_or(Path::new("/"));
    for ancestor in dir.ancestors() {
        if config
            .root_markers
            .iter()
            .any(|marker| ed.files().metadata(&ancestor.join(marker)).is_ok())
        {
            return ancestor.to_owned();
        }
    }
    ed.project_of(path).unwrap_or_else(|| dir.to_owned())
}

pub(crate) fn lsp_start_server(ed: &mut Ed, config: &LspServer, root: &Path) -> Option<ServerId> {
    let mut missing = Vec::new();
    for words in &config.commands {
        let Some((program, args)) = words.split_first() else {
            continue;
        };
        let command = ProcessCommand::new(program.clone())
            .args(args.iter().cloned())
            .dir(root)
            .runs_code_from(root);
        let child = match ed
            .processes()
            .spawn_piped(&command, &Principal::Core(PACKAGE).into())
        {
            Ok(child) => child,
            Err(error) if error.kind == ProcessErrorKind::NotFound => {
                missing.push(program.clone());
                continue;
            }
            Err(error) => {
                ed.set_message(format!(
                    "Cannot start the {} language server: {}",
                    config.name, error.message
                ));
                return None;
            }
        };
        lsp_mut(ed).next_server += 1;
        let id = lsp_ref(ed).next_server;
        let conn = ed.rpc_connect(Endpoint::Child(child), Framing::ContentLength);
        lsp_mut(ed).servers.insert(
            id,
            Server {
                conn,
                name: config.name.clone(),
                program: program.rsplit('/').next().unwrap_or(program).to_owned(),
                root: root.to_owned(),
                ready: false,
                alive: true,
                queued: Vec::new(),
                capabilities: Json::Null,
                progress: Vec::new(),
            },
        );
        let root_uri = uri_of(root).map_or(Json::Null, Json::String);
        let params = object([
            ("processId", Json::from(i64::from(std::process::id()))),
            ("clientInfo", object([("name", Json::from("edom"))])),
            ("rootUri", root_uri),
            ("rootPath", Json::from(root.display().to_string())),
            (
                "workspaceFolders",
                Json::Array(vec![workspace_folder(root)]),
            ),
            ("capabilities", client_capabilities()),
        ]);
        let state = lsp_mut(ed);
        if let Some(server) = state.servers.get(&id) {
            let request = server
                .conn
                .request("initialize", params, state.initialize_timeout);
            state.pending.insert((id, request), Pending::Initialize);
        }
        return Some(id);
    }
    if lsp_mut(ed).told_missing.insert(config.language.clone()) {
        ed.set_message(format!(
            "No language server for {}: {} not found on PATH",
            config.name,
            missing.join(" or ")
        ));
    }
    None
}

/// Send `message` to `server`, or queue it until the server is ready.
pub(crate) fn lsp_send(ed: &mut Ed, server: ServerId, message: Json) {
    if let Some(server) = lsp_mut(ed).servers.get_mut(&server) {
        if !server.alive {
            return;
        }
        if server.ready {
            server.conn.send(&message);
        } else {
            server.queued.push(Queued::Message(message));
        }
    }
}

/// Send request `method` for `buffer` (its document position at point added when
/// `at_point`), and remember what to do with the answer.
pub(crate) fn lsp_request(
    ed: &mut Ed,
    buffer: BufferId,
    method: &str,
    mut params: Json,
    at_point: bool,
    pending: Pending,
) -> Result<(), WireError> {
    lsp_sync(ed);
    let doc = lsp_ref(ed)
        .docs
        .get(&buffer)
        .ok_or_else(|| lsp_error("No language server for this buffer"))?;
    let (server, uri) = (doc.server, doc.uri.clone());
    if !lsp_ref(ed).servers.get(&server).is_some_and(|s| s.alive) {
        return Err(lsp_error("The language server is not running"));
    }
    if let Some(members) = params.as_object_mut() {
        members.insert("textDocument".into(), object([("uri", Json::from(uri))]));
        if at_point {
            let leaf = ed.buf(buffer)?;
            let at = position(line_pos(leaf.rope(), leaf.point()));
            members.insert("position".into(), at);
        }
    }
    let state = lsp_mut(ed);
    let s = state.servers.get_mut(&server).expect("checked");
    if s.ready {
        let id = s.conn.request(method, params, state.timeout);
        state.pending.insert((server, id), pending);
    } else {
        s.queued.push(Queued::Request {
            method: method.to_owned(),
            params,
            pending,
        });
    }
    Ok(())
}

/// A directory became trusted: buffers left without a server try again, starting with
/// the current one.
pub(crate) fn lsp_trust_changed(ed: &mut Ed) {
    lsp_mut(ed).unserved.clear();
    // A directory no longer trusted runs no project code, including code already
    // running there (spec R38, SEC-0002): its servers stop, and their buffers stay
    // unserved until it is trusted again (the next change clears them).
    let roots: Vec<(ServerId, PathBuf)> = lsp_ref(ed)
        .servers
        .iter()
        .map(|(id, server)| (*id, server.root.clone()))
        .collect();
    for (server, root) in roots {
        if !ed.is_trusted(&root) {
            let buffers = lsp_stop_server(ed, server);
            lsp_mut(ed).unserved.extend(buffers);
        }
    }
    let current = ed.current_buffer();
    if lsp_serves(ed, current) {
        ed.lsp_attach(current);
    }
}

/// Whether `buffer` is to be served: `global-lsp-mode` is on, or a package ensured it.
fn lsp_serves(ed: &Ed, buffer: BufferId) -> bool {
    ed.lsp_enabled() || lsp_ref(ed).ensured.contains(&buffer)
}

/// Attach the current buffer, send what changed, close what went, and keep completion
/// and the diagnostic at point up to date. The editor calls this after every command and
/// every batch; it costs a lookup when nothing changed.
pub(crate) fn lsp_after_command(ed: &mut Ed) {
    if !ed.lsp_enabled() {
        if lsp_ref(ed).ensured.is_empty() {
            return;
        }
        // Only the buffers a package ensured are served: forget the killed ones.
        let gone: Vec<BufferId> = lsp_ref(ed)
            .ensured
            .iter()
            .copied()
            .filter(|b| ed.buffer(*b).is_none())
            .collect();
        for buffer in gone {
            lsp_mut(ed).ensured.remove(&buffer);
        }
    }
    let current = ed.current_buffer();
    ed.lsp_attach(current);
    lsp_sync(ed);
    lsp_stop_idle_servers(ed, std::time::Instant::now());
    let Some(leaf) = ed.buffer(current) else {
        return;
    };
    let now = (current, leaf.point(), leaf.rev());
    let before = lsp_mut(ed).last.replace(now);
    if before == Some(now) {
        return;
    }
    // The diagnostic at point, when point arrives on one and nothing else is said.
    if ed.completion_session().is_none()
        && ed.message().is_none()
        && before.is_none_or(|(b, p, _)| b != now.0 || p != now.1)
    {
        if let Some(diagnostic) = ed
            .diagnostics(current)
            .into_iter()
            .find(|d| d.start <= now.1 && (now.1 < d.end || d.start == d.end))
        {
            ed.set_message_unlogged(diagnostic.message);
        }
    }
}

/// Send `didChange` for every document whose buffer changed, and `didClose` for those
/// whose buffer is gone.
pub(crate) fn lsp_sync(ed: &mut Ed) {
    let buffers: Vec<BufferId> = lsp_ref(ed).docs.keys().copied().collect();
    for buffer in buffers {
        if ed.buffer(buffer).is_none() {
            if let Some(doc) = lsp_mut(ed).docs.remove(&buffer) {
                lsp_send(
                    ed,
                    doc.server,
                    notification(
                        "textDocument/didClose",
                        object([("textDocument", object([("uri", Json::String(doc.uri))]))]),
                    ),
                );
            }
            lsp_mut(ed).unserved.remove(&buffer);
            continue;
        }
        let Some(take) = ed.journal_take(buffer) else {
            continue;
        };
        let doc = &lsp_ref(ed).docs[&buffer];
        let server = doc.server;
        let kind = lsp_ref(ed)
            .servers
            .get(&server)
            .map_or(0, Server::sync_kind);
        let changes = match take {
            JournalTake::Edits(edits) if edits.is_empty() => continue,
            JournalTake::Edits(edits) if kind == 2 => Json::Array(
                edits
                    .into_iter()
                    .map(|edit| {
                        object([
                            (
                                "range",
                                object([
                                    ("start", position(edit.start)),
                                    ("end", position(edit.end)),
                                ]),
                            ),
                            ("text", Json::String(edit.text)),
                        ])
                    })
                    .collect(),
            ),
            _ if kind == 0 => continue,
            _ => {
                let text = ed.buffer(buffer).map(Buffer::text).unwrap_or_default();
                Json::Array(vec![object([("text", Json::String(text))])])
            }
        };
        let doc = lsp_mut(ed).docs.get_mut(&buffer).expect("listed");
        doc.version += 1;
        let message = notification(
            "textDocument/didChange",
            object([
                (
                    "textDocument",
                    object([
                        ("uri", Json::from(doc.uri.clone())),
                        ("version", Json::from(doc.version)),
                    ]),
                ),
                ("contentChanges", changes),
            ]),
        );
        lsp_send(ed, server, message);
    }
}

/// The buffer is being removed: close its document.
pub(crate) fn lsp_forget(ed: &mut Ed, buffer: BufferId) {
    lsp_mut(ed).unserved.remove(&buffer);
    if let Some(doc) = lsp_mut(ed).docs.remove(&buffer) {
        lsp_send(
            ed,
            doc.server,
            notification(
                "textDocument/didClose",
                object([("textDocument", object([("uri", Json::String(doc.uri))]))]),
            ),
        );
    }
}

/// The file `buffer` visits has a new path: close the document under its old URI and
/// open it again under the new one (with the server for the new path's language). Does
/// nothing for a buffer the client never looked at.
pub(crate) fn lsp_file_moved(ed: &mut Ed, buffer: BufferId) {
    if !lsp_ref(ed).docs.contains_key(&buffer) && !lsp_ref(ed).unserved.contains(&buffer) {
        return;
    }
    lsp_forget(ed, buffer);
    ed.journal_stop(buffer);
    ed.clear_diagnostics(buffer, LSP_OWNER);
    ed.lsp_attach(buffer);
}

/// The buffer was saved.
pub(crate) fn lsp_did_save(ed: &mut Ed, buffer: BufferId) {
    if !lsp_ref(ed).docs.contains_key(&buffer) {
        return;
    }
    lsp_sync(ed);
    let doc = &lsp_ref(ed).docs[&buffer];
    let message = notification(
        "textDocument/didSave",
        object([(
            "textDocument",
            object([("uri", Json::from(doc.uri.clone()))]),
        )]),
    );
    lsp_send(ed, doc.server, message);
}

pub(crate) fn lsp_stop_all(ed: &mut Ed) {
    for (_, server) in lsp_mut(ed).servers.drain() {
        server.conn.close();
    }
    let buffers: Vec<BufferId> = lsp_ref(ed).docs.keys().copied().collect();
    for buffer in buffers {
        ed.journal_stop(buffer);
        ed.clear_diagnostics(buffer, LSP_OWNER);
    }
    lsp_mut(ed).docs.clear();
    lsp_mut(ed).by_root.clear();
    lsp_mut(ed).pending.clear();
    lsp_mut(ed).later = None;
    lsp_mut(ed).unserved.clear();
    lsp_completion_close(ed, None);
}

/// Stop the servers that have served no buffer for `lsp-idle-server-timeout` seconds,
/// once more than [`IDLE_SERVERS_KEPT`] run (spec/packages/lsp.md#R63).
pub(crate) fn lsp_stop_idle_servers(ed: &mut Ed, now: std::time::Instant) {
    let serving: HashSet<ServerId> = lsp_ref(ed).docs.values().map(|d| d.server).collect();
    let ids: Vec<ServerId> = lsp_ref(ed).servers.keys().copied().collect();
    let state = lsp_mut(ed);
    state
        .idle_since
        .retain(|id, _| ids.contains(id) && !serving.contains(id));
    for id in &ids {
        if !serving.contains(id) {
            state.idle_since.entry(*id).or_insert(now);
        }
    }
    let timeout = match ed.setting_value(&format!("{PACKAGE}-{IDLE_SERVER_TIMEOUT}")) {
        Some(Value::Int(secs)) => Duration::from_secs(secs.clamp(0, 1_000_000_000).unsigned_abs()),
        _ => Duration::from_secs(DEFAULT_IDLE_SERVER_TIMEOUT.unsigned_abs()),
    };
    let idle: Vec<(ServerId, std::time::Instant)> = lsp_ref(ed)
        .idle_since
        .iter()
        .map(|(id, at)| (*id, *at))
        .collect();
    let stop = idle_servers_to_stop(&idle, ids.len(), now, timeout, IDLE_SERVERS_KEPT);
    for id in stop {
        let name = lsp_ref(ed)
            .servers
            .get(&id)
            .map(|s| s.name.clone())
            .unwrap_or_default();
        lsp_stop_server(ed, id);
        lsp_mut(ed).idle_since.remove(&id);
        ed.set_message(format!(
            "The {name} language server served no buffer for a while and was stopped"
        ));
    }
}

/// Kill `server` and forget it: its pending requests dropped, every buffer it served
/// detached (its diagnostics and their counts cleared, its journal stopped). The
/// buffers it served, which attach again when next current unless marked unserved.
pub(crate) fn lsp_stop_server(ed: &mut Ed, server: ServerId) -> Vec<BufferId> {
    if let Some(old) = lsp_mut(ed).servers.remove(&server) {
        old.conn.close();
    }
    let state = lsp_mut(ed);
    state.by_root.retain(|_, id| *id != server);
    state.pending.retain(|(of, _), _| *of != server);
    if state.later.is_some_and(|(s, _)| s == server) {
        state.later = None;
    }
    let attached: Vec<BufferId> = state
        .docs
        .iter()
        .filter(|(_, doc)| doc.server == server)
        .map(|(buffer, _)| *buffer)
        .collect();
    for buffer in &attached {
        lsp_mut(ed).docs.remove(buffer);
        ed.clear_diagnostics(*buffer, LSP_OWNER);
        ed.journal_stop(*buffer);
    }
    lsp_completion_close(ed, Some(&attached));
    attached
}

/// `server` failed to start (`initialize` refused or not answered): kill it and mark it
/// Stopped, its queued messages and pending requests dropped, and say why. Its buffers
/// stay attached to it, Stopped, until `lsp-restart` (spec R34, R35).
pub(crate) fn lsp_server_failed(ed: &mut Ed, server: ServerId, reason: &str) {
    let Some(s) = lsp_mut(ed).servers.get_mut(&server) else {
        return;
    };
    if !s.alive {
        return;
    }
    s.alive = false;
    s.queued.clear();
    s.progress.clear();
    s.conn.close();
    let name = s.name.clone();
    let state = lsp_mut(ed);
    state.pending.retain(|(of, _), _| *of != server);
    if state.later.is_some_and(|(s, _)| s == server) {
        state.later = None;
    }
    ed.set_message(format!("The {name} language server stopped: {reason}"));
}

/// Take what the servers sent. Called by [`Ed::poll_background`].
pub(crate) fn lsp_poll(ed: &mut Ed) -> bool {
    // A server that floods does not hold up input (SEC-0103): a poll handles what fits
    // in its budget, at most POLL_MESSAGES, and wakes the editor again for the rest.
    let started = std::time::Instant::now();
    let mut ids: Vec<ServerId> = lsp_ref(ed).servers.keys().copied().collect();
    ids.sort_unstable();
    let mut handled = 0;
    // Taken one at a time, a server at a time: a server's reader held at its bound
    // (spec R40) goes on as soon as there is room, and one server does not starve another.
    'poll: loop {
        let mut took = false;
        for &server in &ids {
            let Some(event) = lsp_ref(ed)
                .servers
                .get(&server)
                .and_then(|s| s.conn.take_event())
            else {
                continue;
            };
            took = true;
            handled += 1;
            lsp_handle(ed, server, event);
            if handled >= POLL_MESSAGES || started.elapsed() >= POLL_BUDGET {
                break 'poll;
            }
        }
        if !took {
            break;
        }
    }
    let changed = handled > 0;
    if lsp_ref(ed).servers.values().any(|s| s.conn.has_events()) {
        if let Some(wake) = ed.waker() {
            wake();
        }
    }
    changed
}

pub(crate) fn lsp_handle(ed: &mut Ed, server: ServerId, incoming: RpcEvent) {
    // What a server no longer known sent is ignored (spec R37): it was stopped.
    if !lsp_ref(ed).servers.contains_key(&server) {
        return;
    }
    // One server cannot answer, or time out, another's request (spec R41).
    match incoming {
        RpcEvent::Answer { id, result } => {
            if !lsp_ref(ed).waits_for(server, id) {
                return;
            }
            if lsp_ref(ed).later == Some((server, id)) {
                lsp_mut(ed).later = None;
            }
            let Some(pending) = lsp_mut(ed).pending.remove(&(server, id)) else {
                return;
            };
            let error = match result {
                Ok(result) => return lsp_answer(ed, server, pending, result),
                Err(error) => error,
            };
            match (error.kind, pending) {
                (RpcErrorKind::Remote, Pending::Initialize) => {
                    lsp_server_failed(ed, server, &error.message);
                }
                (RpcErrorKind::Remote, Pending::Completion { .. }) => {}
                (RpcErrorKind::Remote, _) => ed.set_message(error.message),
                (RpcErrorKind::Timeout, Pending::Initialize) => {
                    lsp_server_failed(ed, server, "it did not answer initialize in time");
                }
                (RpcErrorKind::Timeout, pending) => {
                    lsp_send(
                        ed,
                        server,
                        notification("$/cancelRequest", object([("id", Json::from(id as i64))])),
                    );
                    if !matches!(pending, Pending::Completion { .. }) {
                        ed.set_message("The language server did not answer in time");
                    }
                }
                // The connection ended: the close that comes next says so.
                (RpcErrorKind::Closed | RpcErrorKind::Unreachable | RpcErrorKind::Denied, _) => {}
            }
        }
        RpcEvent::Notification { method, params } => match method.as_str() {
            "textDocument/publishDiagnostics" => lsp_diagnostics(ed, server, &params),
            "$/progress" => lsp_work_progress(ed, server, &params),
            "window/showMessage" => {
                if let Some(text) = params["message"].as_str() {
                    ed.set_message(text.to_owned());
                }
            }
            _ => {}
        },
        RpcEvent::Request { id, method, params } => {
            let result = match method.as_str() {
                "workspace/configuration" => {
                    Json::Array(vec![
                        Json::Null;
                        params["items"].as_array().map_or(0, Vec::len)
                    ])
                }
                "workspace/applyEdit" => {
                    // Unasked: only to files the owner has open, below the server's root.
                    match lsp_apply_workspace_edit(ed, server, &params["edit"], false) {
                        Ok(()) => object([("applied", Json::Bool(true))]),
                        Err(error) => object([
                            ("applied", Json::Bool(false)),
                            ("failureReason", Json::from(error.message)),
                        ]),
                    }
                }
                // The one folder `initialize` sent: the server's root.
                "workspace/workspaceFolders" => lsp_ref(ed)
                    .servers
                    .get(&server)
                    .map_or(Json::Null, |s| Json::Array(vec![workspace_folder(&s.root)])),
                "client/registerCapability"
                | "client/unregisterCapability"
                | "window/workDoneProgress/create"
                | "window/showMessageRequest" => Json::Null,
                _ => {
                    let error = object([
                        ("jsonrpc", Json::from("2.0")),
                        ("id", id),
                        (
                            "error",
                            object([
                                ("code", Json::from(-32601)),
                                ("message", Json::from(format!("edom does not do {method}"))),
                            ]),
                        ),
                    ]);
                    lsp_send(ed, server, error);
                    return;
                }
            };
            lsp_send(
                ed,
                server,
                object([
                    ("jsonrpc", Json::from("2.0")),
                    ("id", id),
                    ("result", result),
                ]),
            );
        }
        RpcEvent::Closed { reason, stderr } => {
            let Some(s) = lsp_mut(ed).servers.get_mut(&server) else {
                return;
            };
            if !s.alive {
                return;
            }
            s.alive = false;
            s.queued.clear();
            let last = stderr.lines().last().unwrap_or("").trim().to_owned();
            let name = s.name.clone();
            lsp_mut(ed).pending.retain(|(of, _), _| *of != server);
            ed.set_message(if last.is_empty() {
                format!("The {name} language server stopped: {reason}")
            } else {
                format!("The {name} language server stopped: {reason}: {last}")
            });
        }
    }
}

pub(crate) fn lsp_answer(ed: &mut Ed, server: ServerId, pending: Pending, result: Json) {
    match pending {
        Pending::Initialize => {
            let state = lsp_mut(ed);
            let timeout = state.timeout;
            let Some(s) = state.servers.get_mut(&server) else {
                return;
            };
            s.capabilities = result["capabilities"].clone();
            s.ready = true;
            s.conn
                .send(&notification("initialized", object::<&str>([])));
            for queued in std::mem::take(&mut s.queued) {
                match queued {
                    Queued::Message(message) => s.conn.send(&message),
                    Queued::Request {
                        method,
                        params,
                        pending,
                    } => {
                        let id = s.conn.request(&method, params, timeout);
                        state.pending.insert((server, id), pending);
                    }
                }
            }
        }
        // spec: packages/lsp#R60
        Pending::Definition(asked) | Pending::References(asked) if !lsp_still_there(ed, asked) => {
            ed.set_message("The language server answered after point moved");
        }
        Pending::Definition(_) => {
            let places = locations(&result);
            match places.as_slice() {
                [] => ed.set_message("No definition found"),
                [(path, at)] => {
                    let (path, at) = (path.clone(), *at);
                    if let Err(error) = lsp_jump(ed, &path, at) {
                        ed.set_message(error.message);
                    }
                }
                _ => lsp_pick_places(ed, "Definitions: ", places, Vec::new()),
            }
        }
        Pending::References(_) => {
            let places = locations(&result);
            if places.is_empty() {
                ed.set_message("No references found");
            } else {
                lsp_pick_places(ed, "References: ", places, Vec::new());
            }
        }
        Pending::Hover => {
            let text = hover_text(&result["contents"]);
            ed.set_message(if text.is_empty() {
                "No information at point".to_owned()
            } else {
                text
            });
        }
        Pending::Completion { buffer, start } => lsp_completion_arrived(ed, buffer, start, &result),
        Pending::Rename { buffer, version } => {
            // Edits made since the request, by anyone, are counted first (spec R48).
            lsp_sync(ed);
            if lsp_ref(ed).docs.get(&buffer).map(|d| d.version) != Some(version) {
                ed.set_message("The buffer changed while the language server worked");
                return;
            }
            if let Err(error) = lsp_apply_workspace_edit(ed, server, &result, true) {
                ed.set_message(error.message);
            }
        }
        Pending::Format { buffer, version } => {
            lsp_sync(ed);
            if lsp_ref(ed).docs.get(&buffer).map(|d| d.version) != Some(version) {
                ed.set_message("The buffer changed while it was being formatted");
                return;
            }
            let edits = result.as_array().map_or(&[][..], Vec::as_slice).to_vec();
            if let Err(error) = lsp_apply_text_edits(ed, buffer, &edits) {
                ed.set_message(error.message);
            }
        }
        Pending::CodeActions(asked) => lsp_choose_action(ed, server, result, asked),
        Pending::Execute => {}
    }
}

/// `publishDiagnostics` from `server`, for one of its documents.
pub(crate) fn lsp_diagnostics(ed: &mut Ed, server: ServerId, params: &Json) {
    let Some(uri) = params["uri"].as_str() else {
        return;
    };
    // Only a document of this server's: none publishes into another's (spec R43).
    let Some(buffer) = lsp_ref(ed)
        .docs
        .iter()
        .find(|(_, doc)| doc.uri == uri && doc.server == server)
        .map(|(buffer, _)| *buffer)
    else {
        return;
    };
    let Some(rope) = ed.buffer(buffer).map(|b| b.rope().clone()) else {
        ed.clear_diagnostics(buffer, LSP_OWNER);
        return;
    };
    let diagnostics = params["diagnostics"]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    let diagnostics = &diagnostics[..diagnostics.len().min(DIAGNOSTICS_MAX)];
    let found = diagnostics
        .iter()
        .map(|diagnostic| {
            let range = &diagnostic["range"];
            let start = char_pos(&rope, read_position(&range["start"]));
            let end = char_pos(&rope, read_position(&range["end"])).max(start);
            Diagnostic {
                start,
                end,
                severity: severity(diagnostic["severity"].as_i64()),
                message: diagnostic["message"]
                    .as_str()
                    .unwrap_or("")
                    .chars()
                    .take(DIAGNOSTIC_MESSAGE_MAX)
                    .collect(),
            }
        })
        .collect();
    ed.set_diagnostics(buffer, LSP_OWNER, found);
}

/// `$/progress`: work begun, reported on or ended, under a token the server chose.
pub(crate) fn lsp_work_progress(ed: &mut Ed, server: ServerId, params: &Json) {
    if let Some(s) = lsp_mut(ed).servers.get_mut(&server) {
        update_progress(&mut s.progress, params);
    }
}

pub(crate) fn lsp_pick_places(
    ed: &mut Ed,
    prompt: &str,
    found: Vec<(PathBuf, LinePos)>,
    notes: Vec<String>,
) {
    let root = ed.project_root(ed.current_buffer());
    let places = found
        .into_iter()
        .enumerate()
        .map(|(i, (path, at))| Place {
            path,
            line: at.line,
            character: at.character,
            note: notes.get(i).cloned(),
        })
        .collect();
    ed.remember_jump();
    if let Err(error) = ed.pick_places(root, prompt.to_owned(), places) {
        ed.set_message(error.message);
    }
}

/// Go to `at` in the file at `path`, remembering where point was for `M-,`.
pub(crate) fn lsp_jump(ed: &mut Ed, path: &Path, at: LinePos) -> Result<(), WireError> {
    ed.remember_jump();
    let buffer = ed.open_file(path)?;
    let rope = ed.buf(buffer)?.rope().clone();
    ed.set_point(buffer, char_pos(&rope, at))?;
    ed.windows_after_command();
    Ok(())
}

/// Apply `edits` (LSP `TextEdit`s, against the buffer as it is) to `buffer` as one
/// transaction.
pub(crate) fn lsp_apply_text_edits(
    ed: &mut Ed,
    buffer: BufferId,
    edits: &[Json],
) -> Result<(), WireError> {
    let rope = ed.buf(buffer)?.rope().clone();
    let spans: Vec<(usize, usize, String)> = edits
        .iter()
        .map(|edit| {
            let range = &edit["range"];
            let start = char_pos(&rope, read_position(&range["start"]));
            let end = char_pos(&rope, read_position(&range["end"])).max(start);
            (
                start,
                end,
                edit["newText"].as_str().unwrap_or("").to_owned(),
            )
        })
        .collect();
    // Edits that overlap give text no edit asked for: none is made (spec R51).
    let Some(spans) = edit_order(spans) else {
        let name = ed
            .buffer_file(buffer)
            .map_or_else(|| "the buffer".to_owned(), |path| ed.abbreviate_path(path));
        return Err(lsp_error(format!(
            "The language server's edits overlap in {name}"
        )));
    };
    ed.edit(buffer, TxnSource::Native, None, |rec| {
        for (start, end, text) in &spans {
            if end > start {
                rec.delete(*start, *end)?;
            }
            if !text.is_empty() {
                rec.insert(*start, text)?;
            }
        }
        Ok(())
    })?;
    Ok(())
}

/// Give `buffer` the text `before` back, taking back edits made to it, and mark it
/// unmodified if it was not `was_modified`.
/// Apply a `WorkspaceEdit` of `server`: to the buffers that visit its files, visiting
/// those that no buffer visits (they are left unsaved, as eglot leaves them). Every file
/// must be below the server's root, which is trusted; an edit the owner did not ask for
/// (`asked` false: `workspace/applyEdit`) may change only files that are open. Otherwise
/// nothing is changed (security audit A-11).
pub(crate) fn lsp_apply_workspace_edit(
    ed: &mut Ed,
    server: ServerId,
    edit: &Json,
    asked: bool,
) -> Result<(), WireError> {
    // Each file's edits, in the edit's order, with the document version they are for
    // (`None`: the current one).
    let mut by_file: Vec<(String, Vec<Json>, Option<i64>)> = Vec::new();
    match edit["documentChanges"].as_array() {
        // With `documentChanges`, `changes` is not read (LSP 3.17; spec R49): a server
        // that sends both would have every file changed twice.
        Some(document_changes) => {
            for change in document_changes {
                // A file operation: edom announces no `resourceOperations`, and changes
                // files only through their buffers.
                if let Some(kind) = change["kind"].as_str() {
                    return Err(lsp_error(format!(
                        "The language server wanted to {kind} a file, which edom does not do"
                    )));
                }
                if let Some(uri) = change["textDocument"]["uri"].as_str() {
                    by_file.push((
                        uri.to_owned(),
                        change["edits"]
                            .as_array()
                            .map_or(&[][..], Vec::as_slice)
                            .to_vec(),
                        change["textDocument"]["version"].as_i64(),
                    ));
                }
            }
        }
        None => {
            if let Json::Object(changes) = &edit["changes"] {
                for (uri, edits) in changes {
                    by_file.push((
                        uri.clone(),
                        edits.as_array().map_or(&[][..], Vec::as_slice).to_vec(),
                        None,
                    ));
                }
            }
        }
    }
    if by_file.is_empty() {
        return Err(lsp_error("The language server proposed no change"));
    }
    let files = by_file
        .iter()
        .map(|(uri, _, _)| uri.as_str())
        .collect::<HashSet<&str>>()
        .len();
    let edits: usize = by_file.iter().map(|(_, edits, _)| edits.len()).sum();
    // A rename may visit every file it names, on the editor's thread (spec R53).
    if files > WORKSPACE_EDIT_FILES || edits > WORKSPACE_EDIT_EDITS {
        return Err(lsp_error("The language server proposed too large a change"));
    }
    // The versions the edits are checked against are those of every edit made so far.
    lsp_sync(ed);
    let root = lsp_ref(ed).servers.get(&server).map(|s| s.root.clone());
    // Inside the root with links resolved (spec R52): a link inside it to elsewhere
    // (even to another trusted directory) is outside it. A file that does not exist is
    // its directory's, resolved, and its name.
    let files_access = ed.files();
    let resolve = |path: &Path| -> Option<PathBuf> {
        files_access.canonicalize(path).ok().or_else(|| {
            let parent = files_access.canonicalize(path.parent()?).ok()?;
            Some(parent.join(path.file_name()?))
        })
    };
    let root = root.map(|root| resolve(&root).unwrap_or(root));
    for (uri, _, version) in &by_file {
        let path = path_of(uri).ok_or_else(|| lsp_error(format!("Not a file: {uri}")))?;
        let inside = root
            .as_deref()
            .is_some_and(|root| resolve(&path).is_some_and(|resolved| resolved.starts_with(root)))
            && ed.is_trusted(&path);
        if !inside {
            return Err(lsp_error(format!(
                "The language server wanted to change {}, outside its project",
                ed.abbreviate_path(&path)
            )));
        }
        let open = ed.find_file_buffer(&path);
        if !asked && open.is_none() {
            return Err(lsp_error(format!(
                "The language server wanted to change {}, which is not open",
                ed.abbreviate_path(&path)
            )));
        }
        // An edit for another version of the text than the buffer's (spec R50).
        if let Some(version) = version {
            let current = open.and_then(|buffer| lsp_ref(ed).docs.get(&buffer));
            if current.is_none_or(|doc| doc.version != *version) {
                return Err(lsp_error(format!(
                    "The language server's edit is for another version of {}",
                    ed.abbreviate_path(&path)
                )));
            }
        }
    }
    // Every file's buffer first (visiting those no buffer visits), then the edits as one
    // change: if one file's fail, those made are taken back and nothing is changed
    // (spec/packages/model.md#R63).
    let mut targets: Vec<(BufferId, Vec<Json>)> = Vec::new();
    for (uri, edits, _) in by_file {
        let path = path_of(&uri).ok_or_else(|| lsp_error(format!("Not a file: {uri}")))?;
        let buffer = match ed.find_file_buffer(&path) {
            Some(buffer) => buffer,
            None => ed.visit_file(&path)?,
        };
        targets.push((buffer, edits));
    }
    ed.edit_group(TxnSource::Native, |ed| {
        targets
            .iter()
            .try_for_each(|(buffer, edits)| lsp_apply_text_edits(ed, *buffer, edits))
    })?;
    ed.set_message(format!(
        "Changed {files} file{}",
        if files == 1 { "" } else { "s" }
    ));
    Ok(())
}

pub(crate) fn lsp_choose_action(ed: &mut Ed, server: ServerId, result: Json, asked: Asked) {
    let actions: Vec<Json> = result.as_array().map_or(&[][..], Vec::as_slice).to_vec();
    if actions.is_empty() {
        ed.set_message("No code actions here");
        return;
    }
    let titles: Vec<String> = actions
        .iter()
        .enumerate()
        .map(|(i, a)| format!("{}: {}", i + 1, a["title"].as_str().unwrap_or("?")))
        .collect();
    let candidates = titles.iter().map(Candidate::new).collect();
    let prompt = Prompt::call("Code action: ", move |ed, answer| {
        let index = titles
            .iter()
            .position(|t| t == answer)
            .ok_or_else(|| lsp_error("No such code action"))?;
        let action = &actions[index];
        // The text it was computed for, checked now that the owner chose (R58).
        // spec: packages/lsp#R58
        if !lsp_same_version(ed, asked) {
            return Err(lsp_error(
                "The buffer changed while the language server worked",
            ));
        }
        if !action["edit"].is_null() {
            lsp_apply_workspace_edit(ed, server, &action["edit"], true)?;
        }
        let command = if action["command"].is_null() {
            // A bare `Command`.
            (!action["arguments"].is_null() || action["command"].as_str().is_some())
                .then(|| action.clone())
        } else if action["command"].as_str().is_some() {
            Some(action.clone())
        } else {
            Some(action["command"].clone())
        };
        if let Some(command) = command.filter(|c| c["command"].as_str().is_some()) {
            let params = object([
                ("command", command["command"].clone()),
                ("arguments", command["arguments"].clone()),
            ]);
            let state = lsp_mut(ed);
            if let Some(s) = state.servers.get(&server) {
                let id = s
                    .conn
                    .request("workspace/executeCommand", params, state.timeout);
                state.pending.insert((server, id), Pending::Execute);
            }
        }
        Ok(AfterPrompt::Done)
    })
    .candidates(candidates)
    .require_match(true);
    if let Err(error) = ed.prompt(prompt) {
        ed.set_message(error.message);
    }
}

/// Where the symbol before point starts, and how long it is.
pub(crate) fn lsp_symbol_before_point(ed: &Ed, buffer: BufferId) -> Option<(usize, usize)> {
    let leaf = ed.buffer(buffer)?;
    let point = leaf.point();
    let mut start = point;
    while start > 0 && leaf.char_at(start - 1).is_some_and(is_word) {
        start -= 1;
    }
    Some((start, point - start))
}

/// Ask for completion at point, after `delay` unless more typing comes first.
pub(crate) fn lsp_request_completion(
    ed: &mut Ed,
    buffer: BufferId,
    delay: Option<Duration>,
) -> Result<(), WireError> {
    let (start, _) = lsp_symbol_before_point(ed, buffer).ok_or_else(|| lsp_error("No buffer"))?;
    if delay.is_none() {
        return lsp_request(
            ed,
            buffer,
            "textDocument/completion",
            object::<&str>([]),
            true,
            Pending::Completion { buffer, start },
        );
    }
    let Some(doc) = lsp_ref(ed).docs.get(&buffer) else {
        return Ok(());
    };
    let (server, uri) = (doc.server, doc.uri.clone());
    let Some(s) = lsp_ref(ed).servers.get(&server) else {
        return Ok(());
    };
    if !s.ready || !s.alive || !s.has("completionProvider") {
        return Ok(());
    }
    let leaf = ed.buf(buffer)?;
    let params = object([
        ("textDocument", object([("uri", Json::String(uri))])),
        ("position", position(line_pos(leaf.rope(), leaf.point()))),
    ]);
    // The one waiting is replaced: forgotten, and not sent.
    lsp_drop_later(ed);
    let state = lsp_mut(ed);
    let delay = delay.unwrap_or_default();
    let id = state.servers[&server].conn.request_later(
        "textDocument/completion",
        params,
        delay,
        state.timeout,
    );
    state.later = Some((server, id));
    state
        .pending
        .insert((server, id), Pending::Completion { buffer, start });
    Ok(())
}

pub(crate) fn lsp_drop_later(ed: &mut Ed) {
    if let Some((server, id)) = lsp_mut(ed).later.take() {
        lsp_mut(ed).pending.remove(&(server, id));
        if let Some(s) = lsp_ref(ed).servers.get(&server) {
            s.conn.cancel(id);
        }
    }
}

/// The completion function: after a pause, ask the server when it is ready, the request
/// waiting out the pause; at once, ask it or say why not. The candidates come later.
fn lsp_complete(
    ed: &mut Ed,
    buffer: BufferId,
    trigger: CompletionTrigger,
) -> Result<CompletionReply, WireError> {
    match trigger {
        CompletionTrigger::Idle(delay) => {
            if !lsp_serves(ed, buffer) || !ed.lsp_ready(buffer) {
                return Ok(CompletionReply::None);
            }
            lsp_request_completion(ed, buffer, Some(delay))?;
        }
        CompletionTrigger::Now => lsp_request_completion(ed, buffer, None)?,
    }
    Ok(CompletionReply::Later)
}

/// The answer came: offered while the symbol before point still starts where it did.
pub(crate) fn lsp_completion_arrived(ed: &mut Ed, buffer: BufferId, start: usize, result: &Json) {
    if lsp_symbol_before_point(ed, buffer).is_none_or(|(now_start, _)| now_start != start) {
        return;
    }
    let list = format!(
        "lsp:{}",
        ed.lsp_server_of(buffer).map_or("", |(name, _)| name)
    );
    ed.completion_offer(
        PACKAGE,
        Completion::new(buffer, start, completion_items(result), list),
    );
}

/// Close the candidates this package offered (in one of `buffers`, if given).
fn lsp_completion_close(ed: &mut Ed, buffers: Option<&[BufferId]>) {
    if ed
        .completion_session()
        .is_some_and(|s| s.function() == PACKAGE && buffers.is_none_or(|b| b.contains(&s.buffer)))
    {
        ed.completion_abort();
    }
}

/// Where a request is made in `buffer`: its point and its document's version, the
/// edits made so far counted (R15).
fn lsp_asked(ed: &mut Ed, buffer: BufferId) -> Asked {
    lsp_sync(ed);
    Asked {
        buffer,
        point: ed.buffer(buffer).map_or(0, |b| b.point()),
        version: lsp_ref(ed).docs.get(&buffer).map_or(0, |d| d.version),
    }
}

/// Whether the document of `asked` is still at its version, the edits made since
/// counted.
fn lsp_same_version(ed: &mut Ed, asked: Asked) -> bool {
    lsp_sync(ed);
    lsp_ref(ed).docs.get(&asked.buffer).map(|d| d.version) == Some(asked.version)
}

/// Whether the owner is still where `asked` was made: its buffer current in the
/// selected window, at its point, at its version (R60).
fn lsp_still_there(ed: &mut Ed, asked: Asked) -> bool {
    let window = ed.selected_window();
    ed.window_buffer(window) == Some(asked.buffer)
        && ed.buffer(asked.buffer).map(|b| b.point()) == Some(asked.point)
        && lsp_same_version(ed, asked)
}

#[cfg(test)]
mod tests {
    use super::*;

    // spec: packages/lsp#R63
    #[test]
    fn idle_servers_stop_only_past_the_timeout_and_past_eight() {
        let now = std::time::Instant::now();
        let ago = |secs| now - Duration::from_secs(secs);
        let ten = Duration::from_secs(600);
        let idle = [(1, ago(700)), (2, ago(900)), (3, ago(100))];
        // Eight running or fewer: none stops, however long idle.
        assert!(idle_servers_to_stop(&idle, 8, now, ten, IDLE_SERVERS_KEPT).is_empty());
        // Ten running: two may go; of the idle ones past ten minutes, the longest first.
        assert_eq!(
            idle_servers_to_stop(&idle, 10, now, ten, IDLE_SERVERS_KEPT),
            [2, 1]
        );
        assert_eq!(
            idle_servers_to_stop(&idle, 9, now, ten, IDLE_SERVERS_KEPT),
            [2]
        );
        // 0 keeps every server.
        assert!(idle_servers_to_stop(&idle, 20, now, Duration::ZERO, IDLE_SERVERS_KEPT).is_empty());
    }

    #[test]
    fn the_default_setting_names_the_default_servers_programs() {
        let servers = default_lsp_servers();
        assert_eq!(servers.len(), DEFAULT_SERVER_PROGRAMS.len());
        let programs: Vec<&str> = servers
            .iter()
            .flat_map(|server| &server.commands)
            .filter_map(|words| words.first())
            .map(String::as_str)
            .collect();
        // What the setting grants is the programs of its command lines, not their arguments.
        let default = default_server_programs();
        assert_eq!(
            SERVER_PROGRAMS_KIND.check_value(&default),
            Some(default.clone())
        );
        assert_eq!(SERVER_PROGRAMS_KIND.programs(&default), programs);
        assert!(programs.contains(&"gopls") && !programs.contains(&"--stdio"));
        assert_eq!(servers[0].language, "helia");
        let typst = &servers[1];
        assert_eq!(typst.language, "typst");
        assert_eq!(typst.commands, [["tinymist"], ["typst-lsp"]]);
        let rust = servers.iter().find(|s| s.language == "rust").unwrap();
        assert_eq!(rust.root_markers, ["Cargo.toml"]);
        let antt = servers.iter().find(|s| s.language == "antt").unwrap();
        assert_eq!(antt.commands, [["antt", "lsp"]]);
        assert_eq!(antt.root_markers, ["antt-project.json"]);
        let ts = servers.iter().find(|s| s.language == "javascript").unwrap();
        let ids: Vec<&str> = ts.modes.iter().map(|m| m.language.as_str()).collect();
        assert_eq!(ids, ["javascript", "typescript", "typescriptreact"]);
    }

    #[test]
    fn entries_are_read_as_eglot_writes_them() {
        let s = |w: &str| Value::Str(w.to_owned());
        let l = Value::List;
        // (zig-mode . ("zls")), ((c-mode c++-mode) "clangd" "--background-index"),
        // ((js-mode :language-id "js") ("a") ("b" "--stdio")), (rust-mode . "ra").
        let value = l(vec![
            l(vec![s("zig-mode"), s("zls")]),
            l(vec![
                l(vec![s("c-mode"), s("c++-mode")]),
                s("clangd"),
                s("--background-index"),
            ]),
            l(vec![
                l(vec![s("js-mode"), s(":language-id"), s("js")]),
                l(vec![s("a")]),
                l(vec![s("b"), s("--stdio")]),
            ]),
            l(vec![s("rust-mode"), s("ra")]),
        ]);
        assert!(SERVER_PROGRAMS_KIND.check_value(&value).is_some());
        assert_eq!(
            SERVER_PROGRAMS_KIND.programs(&value),
            ["zls", "clangd", "a", "b", "ra"]
        );
        let servers = servers_from(&value);
        assert_eq!(servers.len(), 4);
        assert_eq!(servers[0].language, "zig");
        assert_eq!(servers[0].commands, [["zls"]]);
        assert_eq!(servers[1].language, "c");
        assert_eq!(servers[1].modes[1].language, "cpp");
        assert_eq!(servers[1].commands, [["clangd", "--background-index"]]);
        assert_eq!(servers[2].language, "js");
        assert_eq!(servers[2].commands, [vec!["a"], vec!["b", "--stdio"]]);
        assert_eq!(servers[3].commands, [["ra"]]);
        // A mode with no command, or a number for a program, is not an entry.
        assert!(SERVER_PROGRAMS_KIND
            .check_value(&l(vec![l(vec![s("zig-mode")])]))
            .is_none());
        assert!(SERVER_PROGRAMS_KIND
            .check_value(&l(vec![l(vec![s("zig-mode"), Value::Int(3)])]))
            .is_none());
    }

    #[test]
    fn language_ids_are_lsps_names() {
        assert_eq!(language_id("go-ts-mode"), "go");
        assert_eq!(language_id("python-mode"), "python");
        assert_eq!(language_id("tsx-ts-mode"), "typescriptreact");
        assert_eq!(language_id("c++-ts-mode"), "cpp");
        assert_eq!(language_id("lean4-mode"), "lean");
        assert_eq!(language_id("helia-mode"), "helia");
    }

    // spec: packages/lsp#R20
    #[test]
    fn a_title_starts_in_lower_case() {
        assert_eq!(lower_first("Indexing"), "indexing");
        assert_eq!(lower_first("Roots Scanned"), "roots Scanned");
        assert_eq!(lower_first(""), "");
    }

    // spec: packages/lsp#R19, packages/lsp#R22
    #[test]
    fn snippets_become_text_and_hovers_lose_their_fences() {
        assert_eq!(unsnippet("foo(${1:x}, $2)$0"), "foo(x, )");
        assert_eq!(unsnippet("a\\$b"), "a$b");
        assert_eq!(
            hover_text(&object([
                ("kind", Json::from("markdown")),
                ("value", Json::from("```rust\nfn f()\n```\nDoes f."))
            ])),
            "fn f()\nDoes f."
        );
        assert_eq!(
            hover_text(&Json::Array(vec![Json::from("a"), Json::from("b")])),
            "a\nb"
        );
    }

    /// Apply `edit_order`'s edits to `text`, as `lsp_apply_text_edits` does.
    fn applied(text: &str, spans: Vec<(usize, usize, &str)>) -> String {
        let mut chars: Vec<char> = text.chars().collect();
        let spans = spans
            .into_iter()
            .map(|(s, e, t)| (s, e, t.to_owned()))
            .collect();
        for (start, end, new) in edit_order(spans).expect("no overlap") {
            chars.splice(start..end, new.chars());
        }
        chars.into_iter().collect()
    }

    // spec: packages/lsp#R24, packages/lsp#R29
    #[test]
    fn edits_at_one_position_apply_in_the_lists_order() {
        // Two inserts at one position: their texts in the list's order.
        assert_eq!(applied("ab", vec![(1, 1, "x"), (1, 1, "y")]), "axyb");
        // An insert and a replacement at one position, either way round.
        assert_eq!(applied("abc", vec![(1, 1, "x"), (1, 2, "Y")]), "axYc");
        assert_eq!(applied("abc", vec![(1, 2, "Y"), (1, 1, "x")]), "aYxc");
        // Out of order in the list: applied from the last position.
        assert_eq!(
            applied("one two", vec![(4, 7, "2"), (0, 3, "1"), (7, 7, "!")]),
            "1 2!"
        );
    }

    fn spans(spans: &[(usize, usize)]) -> Vec<(usize, usize, String)> {
        spans
            .iter()
            .map(|(s, e)| (*s, *e, "x".to_owned()))
            .collect()
    }

    /// Edits whose ranges overlap are refused; edits at one start are one edit, and one
    /// that starts where another ends touches it without overlapping.
    // spec: packages/lsp#R51
    #[test]
    fn overlapping_edits_are_refused() {
        assert!(edit_order(spans(&[(0, 5), (3, 8)])).is_none());
        assert!(
            edit_order(spans(&[(3, 8), (0, 5)])).is_none(),
            "in any order"
        );
        assert!(
            edit_order(spans(&[(0, 5), (2, 2)])).is_none(),
            "an insert inside"
        );
        assert!(edit_order(spans(&[(0, 0), (0, 5), (5, 6)])).is_some());
        assert!(edit_order(spans(&[(0, 3), (3, 3), (3, 4)])).is_some());
        assert_eq!(
            applied("abcdef", vec![(0, 2, "X"), (2, 4, "Y"), (4, 6, "Z")]),
            "XYZ"
        );
    }

    /// The mode line's job: the title cut and on one line, the percentage or the message,
    /// at most 49 characters.
    // spec: packages/lsp#R20, packages/lsp#R44
    #[test]
    fn the_job_is_one_short_line() {
        let progress = LspProgress {
            title: "Indexing\nthe whole\tworkspace, slowly".to_owned(),
            message: Some("step\r\n1 of a great many steps to come".to_owned()),
            percentage: None,
        };
        let text = job_text(&progress);
        assert_eq!(text, "indexing the whole works step  1 of a great many");
        assert!(text.chars().count() <= 49);
        assert!(!text.chars().any(char::is_control));
        let progress = LspProgress {
            title: "Roots".to_owned(),
            message: Some("ignored".to_owned()),
            percentage: Some(250),
        };
        assert_eq!(job_text(&progress), "roots 100%");
        let none = LspProgress::default();
        assert_eq!(job_text(&none), "");
    }

    fn work(kind: &str, token: &str) -> Json {
        object([
            ("token", Json::from(token)),
            (
                "value",
                object([
                    ("kind", Json::from(kind)),
                    ("title", Json::from(format!("work {token}"))),
                    ("message", Json::from("going")),
                ]),
            ),
        ])
    }

    /// At most 64 pieces of work are kept per server, the oldest dropped; a token begun again
    /// replaces its work; reports and ends of unknown tokens do nothing.
    // spec: packages/lsp#R45
    #[test]
    fn work_begun_is_bounded_and_the_latest_shown() {
        let mut progress = Vec::new();
        for n in 0..70 {
            update_progress(&mut progress, &work("begin", &n.to_string()));
        }
        assert_eq!(progress.len(), PROGRESS_MAX);
        assert_eq!(progress[0].0, "6", "the oldest dropped");
        assert_eq!(progress.last().unwrap().1.title, "work 69");
        update_progress(&mut progress, &work("begin", "10"));
        assert_eq!(progress.len(), PROGRESS_MAX);
        assert_eq!(progress.last().unwrap().0, "10", "begun again: the latest");
        update_progress(&mut progress, &work("report", "nope"));
        update_progress(&mut progress, &work("end", "nope"));
        assert_eq!(progress.len(), PROGRESS_MAX);
        update_progress(&mut progress, &work("end", "10"));
        assert_eq!(progress.len(), PROGRESS_MAX - 1);
        assert_eq!(progress.last().unwrap().0, "69");
    }

    /// Of a completion answer, items without a label are skipped, the rest ordered by
    /// (sortText or label, label) and the first 200 kept; snippets are text.
    // spec: packages/lsp#R46, packages/lsp#P5
    #[test]
    fn the_first_200_candidates_by_sort_text_are_kept() {
        let mut items: Vec<Json> = (0..250)
            .map(|i| {
                object([
                    ("label", Json::from(format!("item{i:03}"))),
                    ("sortText", Json::from(format!("{:03}", 249 - i))),
                ])
            })
            .collect();
        items.push(object([("sortText", Json::from("000"))]));
        items.push(object([
            ("label", Json::from("snip")),
            ("sortText", Json::from("000")),
            ("insertText", Json::from("snip(${1:x})$0")),
            ("insertTextFormat", Json::from(2)),
            (
                "labelDetails",
                object([("description", Json::from("a\n  b"))]),
            ),
        ]));
        let kept = completion_items(&object([("items", Json::Array(items.clone()))]));
        assert_eq!(kept.len(), COMPLETION_MAX);
        let labels: Vec<&str> = kept.iter().map(|c| c.label.as_str()).collect();
        // "000" ties: by label, so item249 before snip.
        assert_eq!(&labels[..3], ["item249", "snip", "item248"]);
        assert_eq!(labels[COMPLETION_MAX - 1], "item051");
        assert_eq!(kept[1].insert, "snip(x)");
        assert_eq!(kept[1].annotation, "a b");
        // A bare array is an answer too.
        assert_eq!(completion_items(&Json::Array(items)).len(), COMPLETION_MAX);
        assert!(completion_items(&Json::Null).is_empty());
    }
}
