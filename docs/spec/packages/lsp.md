# The lsp package

The package `lsp` (`packages/lsp`, crate `edom-lsp`) is edom's language-server client, in
the manner of eglot and lsp-mode: one server per language and project root, documents kept
in sync, diagnostics, navigation, hover, completion in a popup, rename, formatting and code
actions (`docs/design/decisions/lsp.md`, LSP-0001 to LSP-0014).

## 1. Scope

In scope: which server a buffer gets and when it is started; the transport; the subset of
the Language Server Protocol sent and answered; positions; documents; diagnostics and their
display; the commands; completion; workspace edits and their bounds; budgets and timeouts;
the mode-line segments; trust and the programs it may run.

Not in scope: the project environment a server runs in (`spec/packages/envrc.md`); the
picker, popup and xref back stack (the core's); helia's server (`spec/packages/helia.md`
uses this package).

## 2. Terms

- **Server entry**: an item of `lsp-server-programs`, `(MODES . CONTACT)`: MODES a mode
  name or a list of them, each a name or `(NAME :language-id "ID")`; CONTACT one command
  line `(PROGRAM ARG...)` or a list of command lines to try in order.
- **Buffer's server**: the first entry whose modes the buffer's major mode is or derives
  from; its language id is the entry's `:language-id`, else the LSP name of the mode's
  language. A server of `set_lsp_servers` may also match by file extension.
- **Root**: the nearest directory above the file holding one of the server's root markers,
  else the editor's project of the file, else the file's directory.
- **Position**: `{line, character}`, line 0-based, `character` in **UTF-16 code units**
  from the line's start. Buffer positions are characters.
- **Doc**: a buffer attached to a server: its URI (`file://`), version and server.

## 3. Interface

Manifest: `lsp`, on by default; no programs listed (the programs are those
`lsp-server-programs` names, and those other packages' settings lend it: helia's
`executable`); no dependencies.

| Setting | Kind | Default | Set by |
|---|---|---|---|
| `lsp-server-programs` | list of `(MODES . CONTACT)`; programs are `Program` | below | the owner only (names programs) |
| `lsp-idle-server-timeout` | integer, seconds | 600 | anyone; 0 keeps every server (R63, D8) |

Default, in order: `helia-mode` → `helia lsp`; `typst-ts-mode` → `tinymist`, else
`typst-lsp`; `lean4-mode` → `lake serve`; `rust-mode` → `rust-analyzer`; `nix-mode` →
`nil`; `js-mode`, `typescript-ts-mode`, `tsx-ts-mode` → `typescript-language-server --stdio`;
`go-ts-mode` → `gopls`; `c-mode`, `c++-mode` → `clangd`; `python-mode` →
`pyright-langserver --stdio`, else `pylsp`; `html-mode` →
`vscode-html-language-server --stdio`; `css-mode` → `vscode-css-language-server --stdio`;
`json-ts-mode` → `vscode-json-language-server --stdio`; `lua-ts-mode` →
`lua-language-server`; `zig-mode` → `zls`; `haskell-mode` →
`haskell-language-server-wrapper --lsp`; `antt-mode` → `antt lsp`.

| Command | Effect | Keys |
|---|---|---|
| `global-lsp-mode` | global minor mode (`external`) | none |
| `lsp-describe-session` | `pure` | none |
| `lsp-find-definition` | `external` | `M-.` (`global`); `g d` (evil normal) |
| `lsp-find-references` | `external` | `M-?` |
| `lsp-hover` | `external` | `K` (evil normal) |
| `lsp-diagnostics` | `local` | `M-g f` |
| `lsp-next-diagnostic` | `local` | none (`M-g n` is the core's `next-error`, which moves through these first) |
| `lsp-previous-diagnostic` | `local` | none (`M-g p`, `previous-error`) |
| `lsp-rename` | `external` | none |
| `lsp-format-buffer` | `external` | none |
| `lsp-code-actions` | `external` | none |
| `lsp-restart` | `external` | none |
Completion's commands, keys and layer are the core's front end's (spec/packages/model.md
R72 to R76: `completion-at-point` on `C-M-i`, the `completion` layer's
`company-select-next`, `-previous`, `company-complete-selection` and `company-abort`); this
package adds the completion function `lsp`.

Diagnostics are ranges of owner `lsp` with faces `error`, `warning`, `info`, `hint`.
Mode-line segments: `lsp-diagnostics` (right, order 0, priority 110) and `lsp` (right,
order 40, priority 40).

Events used: `PostCommand`, `AfterLispBatch`, `BackgroundPoll`, `KillBuffer`, `FindFile`,
`RenameFile`, `AfterSave`, `TrustChanged`, `AfterChangeMajorMode`. Service provided:
`BufferJob`.

Rust (for other packages): trait `Lsp` (`set_lsp`, `set_lsp_servers`, `lsp_attach`,
`lsp_stop_all`, `lsp_programs_under`, `lsp_counts`, `lsp_server_status`,
`set_lsp_timeout`, `set_lsp_initialize_timeout`, ...),
`LspServer`, `LspStatus` (`Starting`, `Ready`, `Stopped`), `PACKAGE`, `LSP_OWNER`,
`LSP_ERROR = "lsp-error"`, the timeouts and constants of section 8.

Functions of the registry (edom decision 0184), by their upstream names:
`eglot-current-server`, `eglot-managed-p`, `lsp-workspace-root` (R65 to R67).

### The namesakes, and their options and hooks

The package stands in for two Emacs packages, and its manifest declares both features
(R68): **lsp-mode**, whose command names it keeps (`lsp-find-definition`, `lsp-rename`,
`lsp-restart`, ...), and **eglot**, whose model it follows (one server per language and
project root, chosen by `eglot-server-programs`'s `(MODES . CONTACT)` entries, with the
setting's shape and defaults) and whose functions its users call to ask about a buffer's
server. Declaring only `lsp-mode` would leave eglot's names outside what design §8.7 and
model R8 let it define; declaring `eglot` too means eglot.el under elisp-lite is refused
while this package is enabled, which is right: two clients would start two servers for one
buffer. The audit (step 11 of edom's package model, 2026-11-30) is against eglot, whose
options describe this package's behaviour, with the lsp-mode options that touch it besides
(lsp-mode's several hundred, most for features not built, are not listed one by one). Each
row is **provided** (edom's equivalent; an upstream option's name is an alias of it
through the manifest's feature, design §8.7), **hard-coded** (what the package does
instead, on purpose) or **out** (why there is nothing); descriptions are from the packages'
manuals and docstrings, in edom's words.

| Option or hook | Status | What edom does, or why not |
|---|---|---|
| `eglot-server-programs` | provided | `edom-lsp-server-programs`, the alias `eglot-server-programs` (and `lsp-server-programs`, the package's former name, for one version); only the owner sets it (decision 0101) |
| `eglot-autoshutdown` | hard-coded | a server serving no buffer is kept, and stopped only past `edom-lsp-idle-server-timeout` once more than 8 run (R63) |
| `eglot-sync-connect` | hard-coded | 0: a command never waits for a server to start; requests are queued while it starts (R33) |
| `eglot-connect-timeout` | hard-coded | 60 s for `initialize` (R34) |
| `eglot-autoreconnect` | hard-coded | nil: a stopped server stays stopped until `lsp-restart` (R35) |
| `eglot-send-changes-idle-time` | hard-coded | changes are sent after each command, as one `didChange` (R15) |
| `eglot-confirm-server-edits` | hard-coded | a server's own edit is applied unasked only to open buffers in its project, and refused otherwise (R25) |
| `eglot-report-progress` | hard-coded | t: work-done progress is the buffer's mode-line job (R20) |
| `eglot-ignored-server-capabilities` | out | the capabilities a server announces are used as announced |
| `eglot-workspace-configuration` | out | `workspace/configuration` is answered with `null` per item (R13); no per-project server settings yet |
| `eglot-stay-out-of` | out | the package does not take over other packages' modes (no flymake, eldoc or xref to stay out of: its diagnostics, hover and navigation are its own) |
| `eglot-extend-to-xref` | out | a definition outside the project opens the file without attaching it to the server |
| `eglot-events-buffer-config`, `eglot-events-buffer-size` | out | no events buffer; `lsp-describe-session` shows the servers |
| `eglot-prefer-plaintext` | hard-coded | Markdown or plain text, as the server sends it, shown as text in the echo area (R19) |
| `eglot-menu-string` | hard-coded | the `lsp` mode-line segment's text |
| `eglot-code-action-indications`, `eglot-code-action-indicator` | out | no indication of available code actions; `lsp-code-actions` asks |
| `eglot-managed-mode-hook` | out | the package runs no hook when a buffer is attached or detached; `eglot-managed-p` says whether one is |
| `eglot-server-initialized-hook`, `eglot-connect-hook` | out | no hook when a server starts or answers `initialize` |
| `lsp-keep-workspace-alive` | hard-coded | t, as `eglot-autoshutdown` above |
| `lsp-auto-guess-root` | hard-coded | t: the root is found by the server's root markers, else the project, else the file's directory (Terms) |
| `lsp-enable-file-watchers` | out | `workspace/didChangeWatchedFiles` is not sent |
| `lsp-log-io` | out | no log of the messages |
| `lsp-mode-hook`, `lsp-after-initialize-hook`, `lsp-after-open-hook` | out | there is no buffer-local `lsp-mode` and no hook for a server's start or a document's opening |

Totals: 1 provided, 11 hard-coded, 11 out (rows; the functions of R65 to R67 besides).

## 4. Behaviour

### Servers

- **R1.** `global-lsp-mode` MUST be on when the package is enabled in an interactive
  session and off in a noninteractive one (tests, benches). Turning it off MUST stop every
  server and drop its diagnostics; disabling the package does the same.
- **R2.** A buffer MUST be attached (R5) when it is current after a command (or a Lisp
  batch) or a file is found, if: the mode is on; remote control does not hold it; it visits
  a file; it has a server entry; and that file has a `file://` URI. A buffer with none of a
  server is remembered as unserved until its major mode changes or the servers change.
- **R3.** One server MUST run per (language id, root). Before starting one:
  - if every command line's program is known not installed, no `.envrc` is in the root or
    above, and the root is not trusted, nothing is asked and the buffer stays unserved
    (LSP-0012);
  - otherwise, if the root is not trusted, the owner MUST be asked once (the core's trust
    question) and nothing starts until it is; trusting attaches the buffer again;
  - then the root's project environment is prepared; while it loads, nothing starts (tried
    again after each command and when it is ready).
- **R4.** Starting MUST try the command lines in order, through the choke point as principal
  `lsp`, in the root, marked as running code from it; the first whose program is found
  runs. If none is found, the client MUST say
  `No language server for NAME: PROGRAMS not found on PATH` once per language. Another start failure:
  `Cannot start the NAME language server: MESSAGE`.
- **R5.** Attaching MUST start the buffer's edit journal and send `textDocument/didOpen`
  with the URI, language id, version 1 and the whole text.
- **R6.** `lsp-restart` MUST stop the buffer's server and start it again. A server whose
  connection closes MUST be marked stopped, its pending requests dropped, and the client say
  `The NAME language server stopped: REASON`, adding its last stderr line when there is one.
- **R7.** Changing `lsp-server-programs` MUST let new servers serve buffers not yet served;
  servers already running keep running.

### Transport

- **R8.** Messages MUST be JSON-RPC 2.0 framed by headers: header lines end in `\r\n` (a
  bare `\n` accepted), `Content-Length` matched case-insensitively, an empty line ends the
  headers. A header line over 8192 bytes, more than 64 header lines, a missing or bad
  `Content-Length`, a body over 64 MiB, or end of input inside a message MUST end the
  connection with that reason: `a header line longer than 8192 bytes`, `more than 64 header
  lines`, `a message without Content-Length` (an empty line with no length before it, even
  as the first line), `bad Content-Length "VALUE"`, `a message of N bytes is too large`,
  `ended inside a header` (after a header line) or `cannot read a message: ERROR` (inside
  the body). End of input before any header line is the server closing its output.
- **R9.** Each server MUST have three threads (reader, stderr drain keeping the last 16 KiB,
  writer); the editor's thread only queues text and takes parsed messages.

### Protocol subset

- **R10.** `initialize` MUST be the first request, with `processId` (edom's), `clientInfo`
  `{name: "edom"}`, the root as `rootUri` and as `rootPath` (its path, for servers older
  than LSP 3.0), the single workspace folder, and client capabilities:
  `general.positionEncodings: ["utf-16"]`;
  `workspace.applyEdit`, `configuration`, `workspaceFolders`;
  `textDocument.synchronization.didSave`; `completion.completionItem.snippetSupport: false`;
  `hover.contentFormat: ["plaintext", "markdown"]`; `definition.linkSupport`; `references`;
  `rename`; `formatting`; `codeAction` with literal kinds `""`, `quickfix`, `refactor`,
  `refactor.extract`, `refactor.inline`, `refactor.rewrite`, `source`,
  `source.organizeImports`; `publishDiagnostics`. Then `initialized`.
- **R11.** Requests sent: `textDocument/definition`, `references`, `hover`, `completion`,
  `rename`, `formatting`, `codeAction`, `workspace/executeCommand`. Notifications sent:
  `textDocument/didOpen`, `didChange`, `didSave`, `didClose`, `$/cancelRequest`.
- **R12.** Notifications handled: `textDocument/publishDiagnostics` (R16),
  `$/progress` (R20), `window/showMessage` (its message in the echo area); others ignored.
- **R13.** Requests answered: `workspace/configuration` with one `null` per item;
  `workspace/applyEdit` with `{applied}` per R25 and R31; `workspace/workspaceFolders` per
  R30; `client/registerCapability`, `client/unregisterCapability`,
  `window/workDoneProgress/create`, `window/showMessageRequest` with `null`. Any other MUST
  be answered with error `-32601` `edom does not do METHOD`.
- **R14.** Positions MUST be sent and read in UTF-16 code units; a position past the line's
  end MUST be clamped to the line's end, a line past the text to the last line.

### Documents

- **R15.** After each command, each attached buffer's journal MUST be taken and, if it holds
  edits, sent as one `didChange` with the next version, whatever made the edits (keys, Lisp,
  undo): incremental when the server's `textDocumentSync` change kind is 2, the whole text
  when it is 1 or not given, nothing when it is 0. A save sends `didSave`; killing the buffer sends `didClose`; a moved
  file is closed under its old URI and opened under its new one.

### Diagnostics

- **R16.** `publishDiagnostics` MUST replace the file's diagnostics: each a range of owner
  `lsp` with face by severity (1 or none `error`, 2 `warning`, 3 `info`, 4 `hint`), moving
  with later edits.
- **R17.** When point arrives on a diagnostic, its message MUST be shown in the echo area.
  `lsp-next-diagnostic` / `-previous-` move to the next / previous one and show it;
  `lsp-diagnostics` lists them in a picker with preview.
- **R18.** The `lsp-diagnostics` segment MUST show `● N` (face `mode-line-error`) for
  errors and `▲ N` (face `mode-line-warning`) for warnings when non-zero; a click runs
  `lsp-diagnostics`.

### Navigation and the rest

- **R19.** `lsp-find-definition` MUST go to the one definition (remembering the jump for
  `xref-go-back`), or list several in a picker with preview; `lsp-find-references` lists
  the references so. `lsp-hover` shows the hover text in the echo area, Markdown fences
  removed.
- **R20.** Work-done progress MUST show as the buffer's mode-line job, its title starting in
  lower case, the message cut to 24 characters. The `lsp` segment shows the server's program
  (newlines as `⏎`), `…` after it while starting, `!` once stopped; a click runs
  `lsp-describe-session`, or `lsp-restart` when stopped.
- **R21.** `lsp-describe-session` MUST say which server the buffer is attached to, where and
  whether it is ready, or `No language server for this buffer`.

### Completion

- **R22.** Completion MUST be asked for after 0.2 s with no typing when at least 2 word
  characters are before point, or at once with `completion-at-point`, through the core's
  front end (model R72, R73), the request waiting out the pause. At most 200 candidates are
  kept. They show in a popup at point (kind, label, detail) with the `completion` layer
  on; typing narrows them (ranked by the core's matcher, by use); snippets become plain
  text.
- **R23.** `company-complete-selection` MUST replace the symbol typed (from its start to
  point) with the candidate's text in one transaction and record the pick (model R76);
  `company-abort`
  closes the popup.

### Edits

- **R24.** A text edit list MUST be applied in one transaction, from the last position to
  the first; an edit whose end is before its start is taken as empty.
- **R25.** A workspace edit (its `changes` and the text-document edits of
  `documentChanges`) MUST be refused, whole, if: it proposes nothing (`The language server
  proposed no change`); a URI is not a file (`Not a file: URI`); a file is outside the
  server's root or in a directory not trusted (`The language server wanted to change PATH,
  outside its project`); or, when the owner did not ask for it (a server's
  `workspace/applyEdit`), a file has no buffer (`... which is not open`). Otherwise each
  file's edits MUST be applied to its buffer (visited if needed, left unsaved) and the
  client say `Changed N file(s)`.
- **R26.** `lsp-rename` MUST read the new name and apply the server's edit as asked;
  `lsp-format-buffer` applies the formatting edits as one undo step; `lsp-code-actions`
  lists the actions as `N: TITLE` (none: `No code actions here`), applies the chosen one's
  edit as asked, then sends its command as `workspace/executeCommand`.

- **R29.** Edits of one list that start at the same position MUST be applied as one edit:
  from that position to the furthest end among them, replaced by their new texts joined in
  the list's order (so inserts at one position appear in the list's order, as LSP says).
- **R30.** `workspace/workspaceFolders` MUST be answered with the one folder `initialize`
  sent: `[{uri, name}]`, the server's root's URI and its last component.
- **R31.** A workspace edit whose `documentChanges` holds a file operation (an item with
  `kind` `create`, `rename` or `delete`) MUST be refused whole with `The language server
  wanted to KIND a file, which edom does not do` (edom announces no `resourceOperations`).
  Every refusal or failure of `workspace/applyEdit` MUST be answered
  `{applied: false, failureReason: MESSAGE}`, MESSAGE the error's.
- **R32.** Applying a workspace edit MUST be all or nothing: after R25's checks, every
  file's buffer is found or visited before any edit is made (a failing visit changes no
  buffer); then each file's edits are applied in turn, and if one file's fail, the files
  already changed MUST be given their text back (unmodified again if they were), and the
  edit fails with that file's error. Buffers visited for it stay open, unmodified.

### Budgets

- **R27.** Each `BackgroundPoll` MUST handle at most 64 messages or 8 ms of messages,
  whichever comes first, and wake the editor again for the rest.
- **R28.** A request MUST time out after 10 s (`initialize` after 60 s): it is cancelled
  with `$/cancelRequest` and, unless it was a completion, the client says
  `The language server did not answer in time`. An error answer is shown in the echo area,
  except for completion.

### Server lifecycle

- **R33.** A server MUST be in one of three states: `Starting` (spawned, `initialize` sent
  and not answered), `Ready` (answered with a result: `initialized` sent, then every message
  queued while Starting, in the order queued, each request's timeout counted from when it is
  sent) and `Stopped` (its connection closed, or killed). The only transitions are Starting →
  Ready, Starting → Stopped and Ready → Stopped; a Stopped server never becomes Ready again,
  and `lsp-restart` makes a new server. A message for a Stopped server MUST be dropped.
- **R34.** If `initialize` is answered with an error or times out (60 s), the server MUST be
  killed and marked Stopped, its queued messages dropped, and the client say R6's message
  with REASON the error's message, or `it did not answer initialize in time`.
- **R35.** A buffer whose (language id, root) has a Stopped server MUST attach to that
  server (no new start), the `lsp` segment shows `!`, and its request commands MUST fail
  with `lsp-error` `The language server is not running`, until `lsp-restart`.
- **R36.** `lsp-restart` MUST kill the buffer's server, drop its pending requests, and
  detach every buffer it served (its ranges of owner `lsp` cleared, its mode-line counts
  cleared, its journal stopped); then attach the current buffer again under R2 to R4 (the
  trust question asked again if the root is no longer trusted). Its other buffers attach
  when next current. With no server for the buffer: `lsp-error`
  `No language server for this buffer`.
- **R37.** A server stopped by R1, R36, R38 or disabling the package MUST be killed through
  its process handle; no `shutdown` or `exit` is sent. A message still in the inbox from a
  server no longer known MUST be ignored.
- **R38.** When the owner stops trusting a directory (`untrust-directory`), every server
  whose root is no longer trusted MUST be stopped as R36 stops one, without starting again;
  its buffers are unserved until the root is trusted again (SEC-0002: no project code runs
  in an untrusted directory, including code already running).

### Messages from a server

- **R39.** A body that is not UTF-8 MUST end the connection with reason
  `a message is not UTF-8`, one that is not JSON with `the server sent bad JSON: ERROR`. A
  JSON value with a string `method` is a request (non-null `id`) or a notification (no or
  null `id`); one without is a response, taken only if its `id` is an unsigned integer; any
  other value MUST be ignored. R6's REASON is the reader's reason, then
  ` (exit status N)` when the server exited with code N; the line it adds is the last line
  of the last 16 KiB of standard error, decoded with U+FFFD for bad UTF-8, trimmed.
- **R40.** Messages read from one server and not yet handled MUST be at most 1024, and at
  most 64 MiB of bodies, together. At either bound the reader MUST stop reading that
  server's output until the editor has taken some (the server then blocks writing); nothing
  is dropped and the queue does not grow past the bound.
- **R41.** A response MUST be taken only for a request pending from the server that sent
  it. One whose id is pending for another server, timed out (R28), dropped (R55), or was
  sent to a server since restarted or stopped MUST be ignored and MUST NOT end the request
  it names.
- **R42.** Request ids MUST come from one counter per session, from 1, never reused. A
  timed-out request's `$/cancelRequest` carries its id; for a Starting server it is queued.
- **R43.** `publishDiagnostics` MUST be taken only for a document attached to the server
  that sent it; a URI of another server's document, or of none, is ignored. At most 10 000
  diagnostics per file are kept (the first in the list's order), each message cut to 4096
  characters; the mode-line counts (R18) count those kept.
- **R44.** The mode-line job of R20 MUST be one line of at most 49 characters: the title
  (its first letter in lower case) cut to 24 characters, then ` N%` when the server gave a
  percentage (clamped to 100; the job's fraction is N × 10 per mille), else a space and the
  message cut to 24 characters; line breaks and other control characters in either are
  written as spaces; white space at both ends trimmed.
- **R45.** At most 64 pieces of work begun and not ended are kept per server; a `begin`
  past that drops the oldest. `begin` with a token already kept replaces it; `report` and
  `end` of an unknown token are ignored. The job shows the latest begun.
- **R46.** Of a completion answer (`CompletionItem[]` or `CompletionList`), items without
  a string `label` MUST be skipped; the rest ordered by (`sortText`, else the label; then
  the label) and the first 200 kept. The text inserted is `textEdit.newText`, else
  `insertText`, else the label, with snippets (`insertTextFormat` 2) as plain text (R22);
  the edit's range and `additionalTextEdits` are not used. The detail shown is
  `labelDetails.description`, else `detail`, each run of white space as one space.
- **R47.** A `definition` or `references` answer MAY be a `Location`, `Location[]`,
  `LocationLink[]` (its `targetSelectionRange`, else `targetRange`) or `null`. An item whose
  URI is not a `file:` URI, or whose path has a `..` component once decoded, MUST be left
  out; with none left the client says `No definition found` or `No references found`. A
  hover with no text says `No information at point`.

### Edits from a server

- **R48.** An answer that edits a buffer (formatting, rename) MUST be applied only if the
  requesting buffer's document version is still the one it had when the request was sent;
  otherwise nothing changes and the client says `The buffer changed while it was being
  formatted` (formatting) or `The buffer changed while the language server worked`
  (rename).
- **R49.** In a workspace edit that has `documentChanges`, `changes` MUST be ignored (LSP
  3.17, `WorkspaceEdit`). A file named by several of its text-document edits has them
  applied in the list's order, each against the text the one before left, in one
  all-or-nothing edit (R32).
- **R50.** A text-document edit whose `textDocument.version` is an integer other than the
  file's document version (R15), or that names a version for a file no document holds,
  MUST refuse the whole workspace edit with `The language server's edit is for another
  version of NAME`; a `null` or missing version is taken as the current one.
- **R51.** Within one text edit list, edits whose ranges overlap MUST refuse the whole list
  with `The language server's edits overlap in NAME`, changing nothing (and the whole
  workspace edit, R32). Edits at one start are R29's, not overlapping; an edit that starts
  where another ends does not overlap it. Ranges are compared after R14's clamping.
- **R52.** R25's "inside the server's root" MUST be decided on the file's path with
  symbolic links resolved (its parent's, for a file that does not exist) against the root
  resolved: a path through a link to outside the root is outside it.
- **R53.** A workspace edit that names more than 1000 files or holds more than 100 000 text
  edits MUST be refused whole with `The language server proposed too large a change`.
- **R54.** A `character` that falls between the two UTF-16 code units of one character MUST
  be read as that character's start.

### Completion, precisely

- **R55.** Automatic completion (R22) MUST be asked for only when the last command typed one
  word character (alphanumeric or `_`) right before point in the same buffer, evil is not
  in normal state, and the buffer's server is Ready and announced `completionProvider`. A
  delayed request is replaced by the next one and dropped, unsent, by any other command. An
  answer MUST be dropped unless its buffer is still current and the symbol before point
  still starts where it did. The popup MUST close when point goes before its start or to
  another buffer, when nothing matches, or when the one match's text equals what is typed
  (the core's front end does this, model R73 to R75).

### Text from a server, shown

- **R56.** Every text from a server that the client shows MUST be bounded and cleaned before
  it reaches the echo area, `*Messages*`, a prompt or a picker: `window/showMessage`'s
  message, an error answer's message (R28), a code action's title (R26) and the stderr line
  of R6 MUST be one line (line breaks and other control characters written as spaces) cut to
  512 characters; a hover's text (R19) and a diagnostic's message (R17, R43) keep their line
  feeds, have every other control character written as a space, and are cut to 4096
  characters. (A server can send up to 64 MiB a message, R8, and `*Messages*` keeps 1000
  entries.)
- **R57.** Of a completion item kept (R46), the label, `filterText` and the detail MUST be
  one line (control characters as spaces) cut to 256 characters each before they are shown
  in the popup or recorded as a pick; an item whose inserted text is over 64 KiB MUST be
  left out, as one without a label is.
- **R61.** A URI from a server whose path, once decoded, holds a control character
  (U+0000 to U+001F or U+007F) MUST be treated as R47 treats one with a `..` component: left
  out of a definition or references answer, and `Not a file: URI` in a workspace edit. (Such
  a path would break the lines of a picker or an export, `spec/packages/wgrep.md#R30`.)

### Answers that arrive late

- **R58.** A code action's edit MUST be applied only if the requesting buffer's document
  version, after the edits made since are counted (R15), is still the one it had when
  `textDocument/codeAction` was sent; this is checked when the owner chooses the action,
  not only when the answer arrives. Otherwise nothing changes, no command is sent, and the
  client says `The buffer changed while the language server worked`.
- **R59.** A workspace edit MUST be refused whole with R50's message for an open document it
  names without a version whose text the server cannot have seen when it computed the edit:
  for an answer (rename, a code action), one whose document version is not the one it had
  when the request was sent; for a server's `workspace/applyEdit`, one that had edits not
  yet sent (R15) when the request was taken. (R48 checks only the requesting buffer; R50
  only the edits that carry a version.)
- **R60.** A `definition` or `references` answer MUST move point, switch buffers or open a
  picker only if the requesting buffer is still current in the selected window and its
  point and document version are those of the request; otherwise it is dropped and the
  client says `The language server answered after point moved`. (A late jump would send the
  owner's next keys to another file.)

### Links, precisely

- **R62.** R52's resolution MUST judge a path whose last component is a symbolic link by the
  link's target, whether the target exists or not: a dangling link to outside the root is
  outside it. Only a path whose last component does not exist at all is judged by its
  directory, resolved, and its name.

### Hardening, third pass (2026-11-22)

- **R63.** Servers MUST be bounded across roots, not only per root: a root is the nearest
  directory with a marker (Terms: Root), so a repository of many crates or packages starts one
  server per crate the owner visits, each a process with three threads and three pipes.
  While more than 8 servers run, a server that has served no document for
  `lsp-idle-server-timeout` seconds (default 600; 0 keeps them) MUST be stopped, the longest
  idle first (the owner's choice, 2026-11-22), and when 16 servers run, starting another MUST stop the one whose last
  document closed longest ago, or, with none idle, ask first
  (`16 language servers are running; start another for ROOT? (yes or no) `).

### A buffer a package serves (2026-11-29)

- **R64.** `Lsp::lsp_ensure(buffer)` MUST serve `buffer` whether or not `global-lsp-mode` is
  on, as `eglot-ensure` in a mode hook does: it is attached at once (R2's rules: its
  language's server, the project trusted) and after every command while it is current, its
  changes sent and its requests answered, until it is killed. With the mode off, no other
  buffer is attached. Turning the mode off stops every server; an ensured buffer is attached
  again at the next command in it. While the package is disabled it does nothing. (The helia
  package ensures its entries, edom-helia HEL-0025.)

### Functions (audit, 2026-11-30)

- **R65.** `eglot-current-server` MUST give, for the current buffer, nil when it is
  attached to no server, else the list `(PROGRAM ROOT)`: the program that runs the server
  (as the `lsp` segment names it) and the absolute root it serves, without a trailing `/`.
  eglot gives an object; edom's value is data, non-nil exactly when eglot's would be.
- **R66.** `eglot-managed-p` MUST give `t` when the current buffer is attached to a server
  (Starting, Ready or Stopped, R33), nil otherwise.
- **R67.** `lsp-workspace-root` MUST give the root of R65 as a string, or nil. Each of the
  three takes no non-nil argument (upstream's optional ones are refused with `bad-input`,
  not ignored), starts nothing and changes nothing (`pure`).
- **R68.** The manifest MUST declare the features `lsp-mode` and `eglot`, and map
  `eglot-server-programs` onto `edom-lsp-server-programs`: the same setting under either
  name.

## 5. State and persistence

In memory: servers (connection, root, name, alive), docs, servers by (language, root),
pending requests, unserved buffers, diagnostics, the delayed completion request, and `set_lsp_servers`'
servers. Nothing is written to disk by the client; files change only through buffers.

## 6. Errors

| Kind | Message | When |
|---|---|---|
| `lsp-error` | `The language server proposed no change`, `Not a file: URI`, `... outside its project`, `... which is not open` | R25 |
| `lsp-error` | `No such code action` | R26 |
| `bad-input` | `FUNCTION: its arguments are not supported here` | R67 |
| `lsp-error` | `No language server for this buffer` | a request command in a buffer with no server |
| (echo area) | `Cannot start the NAME language server: ...`, `The NAME language server stopped: ...`, `The language server did not answer in time`, a server's error message | R4, R6, R28 |
| `lsp-error` | `The language server is not running` | a request command in a buffer whose server is Stopped (R35) |
| `lsp-error` | `No new name given` | `lsp-rename` with an empty name |
| `lsp-error` | `No diagnostics in this buffer`, `This buffer visits no file` | `lsp-next-diagnostic`, `lsp-previous-diagnostic`, `lsp-diagnostics` (R17) |
| `lsp-error` | `The language server wanted to KIND a file, which edom does not do` | R31 |
| `lsp-error` | `The language server's edit is for another version of NAME`, `The language server's edits overlap in NAME`, `The language server proposed too large a change` | R50, R51, R53 |
| (echo area) | `No definition found`, `No references found`, `No information at point`, `No code actions here` | R47, R26 |
| (echo area) | `The buffer changed while it was being formatted`, `The buffer changed while the language server worked` | R48 |
| (echo area) | `Cannot start a thread for PROGRAM: ERROR` (the child is killed, the buffer unserved) | a server's thread cannot be made |
| (echo area) | `The buffer changed while the language server worked` | R58 |
| `lsp-error` | `The language server's edit is for another version of NAME` | R59 |
| (echo area) | `The language server answered after point moved` | R60 |

## 7. Security

A language server runs the project's code, so none starts in a root the owner has not
trusted (R3; SEC-0002), and it is marked as running the root's code. The programs it may
run are exactly those `lsp-server-programs` names as the owner set it, and those helia's
`executable` lends it (decision 0101); a package's code cannot set the setting. A
server's own edits are bounded to open files inside its root, in trusted directories
(R25; SEC-0103); a flood of messages is bounded per poll (R27) and by size (R8).

What a server (or the project code it runs) cannot do through the client:

- start, or keep running, in a directory the owner does not trust (R3, R38);
- change a file outside its root, following a symbolic link out of it (R25, R52); change a
  file no buffer visits unless the owner asked (rename, a code action; R25); create,
  rename or delete a file (R31); write to disk at all (edits go to buffers, left unsaved);
- answer another server's request (R41), or publish diagnostics into another server's
  documents (R43);
- apply an edit computed for text the buffer no longer has (R48, R50, R58, R59), or edits
  that overlap (R51);
- move the owner's point or buffer after he has moved on (R60);
- put unbounded or multi-line text in the echo area, `*Messages*`, a prompt, the popup or a
  picker (R56, R57), or a path that breaks a picker's or an export's lines (R61);
- hold the editor's thread or its memory: frames are bounded (R8), the queue of messages
  not yet handled (R40), a poll's work (R27), diagnostics (R43), progress (R45), completion
  items (R46) and workspace edits (R53).

A server runs as the owner, unsandboxed, once its root is trusted: what it does outside the
client (its own file and network access) is bounded only by that trust (SEC-0002). The
client's bounds on edits (R25, R31, R50 to R53, R58, R59, R62) therefore guard the owner's
text against a buggy or confused server, and would guard against a hostile one once servers
are sandboxed; today they are not what keeps a hostile server off the disk. The bounds on
what reaches the editor's thread and screen (R8, R27, R40, R43, R45, R46, R53, R56, R57)
hold against a hostile server today.

## 8. Performance

- **P1.** Per poll: 64 messages, 8 ms (`POLL_MESSAGES`, `POLL_BUDGET`; R27).
- **P2.** Timeouts: 10 s per request, 60 s for `initialize` (R28).
- **P3.** Limits: header line 8192 bytes, 64 headers, body 64 MiB, stderr kept 16 KiB,
  200 completion candidates.
- **P4.** No JSON is read or framed on the editor's thread (R9).
- **P5.** At most 1024 messages and 64 MiB queued per server (R40); 10 000 diagnostics per
  file (R43); 64 pieces of work per server (R45); 1000 files and 100 000 edits per
  workspace edit (R53). A completion answer's items are looked at on the editor's thread
  only for their sort keys, borrowed, the 200 kept chosen in linear time and only those
  made into candidates (R46). Unmeasured: the editor thread's time to handle one message at
  those bounds (no bench).

## 9. Conformance

Tests in `tests/lsp.rs` (T), unit tests in `src/lib.rs` (U) and
`core/src/jsonrpc.rs` (X), the core's JSON-RPC client the transport is
(spec/packages/model.md R66 to R71).

| Rule | Test |
|---|---|
| R1 | T `turning_the_client_off_or_restarting_clears_the_counts` (off stops the servers, drops diagnostics and counts); on by default unchecked |
| R2 | T `a_file_is_opened_synced_and_diagnosed_and_the_server_answers_requests` |
| R3 | T `tests/lsp.rs::no_trust_question_for_a_server_that_is_not_installed`; envrc's edom-envrc's a_language_server_waits_for_its_projects_environment (edom-envrc's tests/direnv.rs) |
| R4 | T `a_request_with_no_answer_times_out_and_a_missing_server_is_reported_once` |
| R5 | T `a_file_is_opened_synced_and_diagnosed_and_the_server_answers_requests` |
| R6 | unchecked |
| R7 | T `the_owners_server_programs_choose_a_server_by_the_buffers_major_mode` |
| R8 | X `messages_are_framed_and_read_back`, `a_header_block_without_a_length_or_cut_off_ends_the_connection` |
| R9 | unchecked |
| R10 | T `a_file_is_opened_synced_and_diagnosed_and_the_server_answers_requests` |
| R11 | T `a_file_is_opened_synced_and_diagnosed_and_the_server_answers_requests` |
| R12 | T `the_mode_line_counts_diagnostics_and_follows_work_done_progress` |
| R13 | T `the_server_is_told_its_folder_and_file_operations_are_refused_with_a_reason` (folders, applyEdit, an unknown method); the `null` answers unchecked |
| R14 | T `positions_with_astral_characters_are_counted_in_utf16_units` |
| R15 | T `a_file_is_opened_synced_and_diagnosed_and_the_server_answers_requests`, `a_moved_file_is_closed_under_its_old_uri_and_opened_under_the_new_one` |
| R16 | T `a_file_is_opened_synced_and_diagnosed_and_the_server_answers_requests` |
| R17 | T `a_file_is_opened_synced_and_diagnosed_and_the_server_answers_requests` |
| R18 | T `the_mode_line_counts_diagnostics_and_follows_work_done_progress` |
| R19 | T `a_file_is_opened_synced_and_diagnosed_and_the_server_answers_requests`; U `snippets_become_text_and_hovers_lose_their_fences` |
| R20 | T `the_mode_line_counts_diagnostics_and_follows_work_done_progress`; U `a_title_starts_in_lower_case`, `the_job_is_one_short_line` |
| R21 | unchecked |
| R22 | T `completion_comes_after_a_pause_in_typing_and_narrows_as_typing_goes_on`; U `snippets_become_text_and_hovers_lose_their_fences` |
| R23 | T `completion_comes_after_a_pause_in_typing_and_narrows_as_typing_goes_on` |
| R24 | T `a_file_is_opened_synced_and_diagnosed_and_the_server_answers_requests` (formatting); U `edits_at_one_position_apply_in_the_lists_order` |
| R25 | T `a_workspace_edit_that_fails_in_one_file_changes_none` (the answer); the refusals' messages unchecked |
| R26 | T `a_file_is_opened_synced_and_diagnosed_and_the_server_answers_requests` (rename, format); code actions unchecked |
| R27 | unchecked |
| R28 | T `a_request_with_no_answer_times_out_and_a_missing_server_is_reported_once` |
| R29 | U `edits_at_one_position_apply_in_the_lists_order` |
| R30 | T `the_server_is_told_its_folder_and_file_operations_are_refused_with_a_reason` |
| R31 | T `the_server_is_told_its_folder_and_file_operations_are_refused_with_a_reason` |
| R32 | T `a_workspace_edit_that_fails_in_one_file_changes_none`; the taking back by `packages/api/tests/machinery.rs::restoring_a_snapshot_gives_the_text_and_its_saved_state_back` (spec/packages/model.md#R49) |
| R33 | T `a_file_is_opened_synced_and_diagnosed_and_the_server_answers_requests` (messages sent after `initialize`'s answer), `a_server_that_fails_to_initialize_is_stopped` (Starting to Stopped) |
| R34 | T `a_server_that_fails_to_initialize_is_stopped` |
| R35 | T `a_server_that_fails_to_initialize_is_stopped` (requests fail, `!` shown); another buffer attaching to the Stopped server unchecked |
| R36 | T `turning_the_client_off_or_restarting_clears_the_counts` |
| R37 | unchecked |
| R38 | T `a_directory_no_longer_trusted_stops_its_servers` |
| R39 | X `messages_are_framed_and_read_back` (a bad header, bad UTF-8); bad JSON, the exit status unchecked |
| R40 | X `a_full_inbox_holds_the_reader_back_and_drops_nothing` |
| R41 | T `one_server_cannot_answer_or_diagnose_for_another` (answers); timeouts of another's request unchecked |
| R42 | unchecked |
| R43 | T `one_server_cannot_answer_or_diagnose_for_another`, `diagnostics_are_bounded_in_number_and_length` |
| R44 | T `the_mode_line_counts_diagnostics_and_follows_work_done_progress` (title and percentage); U `the_job_is_one_short_line` |
| R45 | U `work_begun_is_bounded_and_the_latest_shown` |
| R46 | T `completion_comes_after_a_pause_in_typing_and_narrows_as_typing_goes_on` (detail on one line); U `the_first_200_candidates_by_sort_text_are_kept` |
| R47 | unchecked |
| R48 | T `a_rename_for_text_since_changed_is_not_applied` (rename); formatting's check unchecked |
| R49 | T `workspace_edits_are_checked_whole_before_anything_changes` (`documentChanges` wins); several edits of one file unchecked |
| R50 | T `workspace_edits_are_checked_whole_before_anything_changes` |
| R51 | T `workspace_edits_are_checked_whole_before_anything_changes`; U `overlapping_edits_are_refused` |
| R52 | T `a_link_out_of_the_root_is_outside_it` |
| R53 | T `workspace_edits_are_checked_whole_before_anything_changes` (files); 100 000 edits unchecked |
| R54 | unchecked |
| R55 | T `completion_comes_after_a_pause_in_typing_and_narrows_as_typing_goes_on` (after a pause, narrowing); normal state, dropping and stale answers unchecked |
| R56 | untested |
| R57 | untested |
| R58 | untested (the check is made when the owner chooses; no fake server answers a code action with an edit) |
| R59 | untested |
| R60 | `a_definition_answered_after_point_moved_is_dropped` (references share the check) |
| R61 | untested |
| R62 | untested |
| P5 | U `the_first_200_candidates_by_sort_text_are_kept` (completion); the rest as R40, R43, R45, R53 |

Setting: U `the_default_setting_names_the_default_servers_programs`,
`entries_are_read_as_eglot_writes_them`, `language_ids_are_lsps_names`; T
`the_owners_server_programs_choose_a_server_by_the_buffers_major_mode`. Real servers (run
when installed): T `rust_analyzer_on_a_tiny_crate`, `lean_through_lake_serve`.

Unchecked: R1's being on by default, R6, R9, R13's `null` answers, R21, R25's refusals
other than `outside its project`, R26's code actions, R27, R35's
other buffers, R37, R39's bad JSON and exit status, R41's timeouts, R42, R47, R48's
formatting, R49's several edits of one file, R53's edit count, R54, R56 to R59, R61, R62 (wholly
unchecked: R6, R9, R21, R27, R37, R42, R47, R54, R56 to R59, R61, R62).

| R63 | `src/lib.rs::tests::idle_servers_stop_only_past_the_timeout_and_past_eight` (the choice; the cap of 16 and its question not built) |
| R64 | `a_buffer_a_package_ensured_is_served_with_the_mode_off` (the killed buffer forgotten unchecked) |
| R65, R66, R67 | `eglot_and_lsp_mode_functions_name_the_buffers_server` (a Stopped server's buffer unchecked) |
| R68 | `eglot_server_programs_is_the_packages_server_programs` |

Third pass (2026-11-22): R63 checked in part in the fourth round.

## 10. Divergences

Found in the third pass (2026-11-21), against `fe4d0822`, by reading the code; the rules
stand, the code is to follow:

- **D1 (R56).** No text from a server is bounded or cleaned before it is shown:
  `window/showMessage` (`src/lib.rs:2069` to `:2071`), an error answer
  (`:2042`), a hover (`:2191` to `:2196`, `hover_text` at `:829`) and a code action's title
  (`:2516`) go whole, line breaks and control characters included, to `set_message` (which
  neither cuts nor cleans, `core/src/editor.rs:1107`, and logs to `*Messages*`) or to the
  prompt; a diagnostic's message is cut to 4096 characters (`:2270`) but not cleaned, and is
  shown at point (`:1792`).
- **D2 (R57).** `completion_items` (`lib.rs:821`) neither cuts nor cleans the
  label, `filterText` or detail (the detail's white space is collapsed only), nor bounds the
  inserted text; the core's front end (`core/src/completion.rs`) hands the label to the
  popup as it is and records it as a pick on `company-complete-selection`.
- **D3 and D5: resolved on 2026-11-22 (branch `data-and-packages`).** `Pending::CodeActions`,
  `Definition` and `References` carry where they were asked (`Asked`: buffer, point,
  version); a chosen code action is refused with `The buffer changed while the language
  server worked` unless the version is still the one asked at, and a definition or
  references answer is dropped with `The language server answered after point moved` unless
  the buffer is current in the selected window at the same point and version. The texts
  as found:
- **D3 (R58).** `Pending::CodeActions` carries no buffer or version (`lib.rs:483` to `:493`,
  sent at `:1547`); the chosen action's edit is applied with no check of the buffer's
  version (`:2526`), however long the owner took to choose. Only a `documentChanges` edit
  that carries a version is caught (R50).
- **D4 (R59).** `Pending::Rename` records only the requesting buffer's version (`:489`,
  checked at `:2201` to `:2207`); the other open documents a `changes` edit names are not
  checked. A server's `workspace/applyEdit` runs `lsp_sync` (`:2437`) and then applies a
  version-less edit to text the server had not been sent.
- **D5 (R60).** `Pending::Definition` and `Pending::References` carry no buffer, point or
  version (`:485`, `:486`); `lsp_answer` jumps or opens the picker whenever the answer
  comes (`:2169` to `:2188`), up to 10 s later.
- **D6 (R61).** `path_of` (`lib.rs:815` to `:827`) refuses `..` but not control characters:
  `file:///p/a%0Ab.rs` gives a path with a line feed, which `lsp_pick_places` passes to the
  core's places picker (`:2291`), and an export of it to wgrep.
- **D7 (R62).** The root check's `resolve` (`lib.rs:2444` to `:2447`) falls back to the
  parent's resolution and the name whenever `canonicalize` fails, which it does for a
  dangling link (`core/src/fs.rs:904`); the link is then judged inside the root, and a save
  of the buffer visited for it writes through the link (`core/src/fs.rs:452`).

Found on 2026-11-21 against `main` (`3d65a33a`) by reading the code; resolved the same day
on the branch `package-fixes-lsp` (LSP-0014), each with a test that fails without the fix:

- **R1, R36** (resolved): the mode-line counts are now cleared with the diagnostics when the
  mode is turned off, the package disabled, or a server restarted or stopped (R38). T
  `turning_the_client_off_or_restarting_clears_the_counts`.
- **R8** (resolved): an empty line with no `Content-Length` before it ends the connection
  (`a message without Content-Length`), and input ending after a header line is `ended
  inside a header`. X `a_header_block_without_a_length_or_cut_off_ends_the_connection`.
- **R10** (resolved in the spec): R10 now names `rootPath`, which the code sends.
- **R15** (fixed in the spec before this pass): R15 says the whole text is sent for change
  kind 1 or none, nothing for 0.
- **R34** (resolved): an error answer to `initialize`, or none in time, kills the server and
  marks it Stopped, its queue dropped, with R6's message. T
  `a_server_that_fails_to_initialize_is_stopped`.
- **R38** (resolved): `untrust-directory` now runs `trust-changed-hook` (the core ran it only
  for trusting; `core/src/trust.rs`, `spec/input/settings-hooks-modes.md`,
  `spec/security/grants-trust.md#R22`), and the client stops every server whose root is no
  longer trusted, leaving its buffers unserved. T
  `a_directory_no_longer_trusted_stops_its_servers`.
- **R40** (resolved): the inbox holds at most 1024 messages and 64 MiB of bodies per server;
  at either the server's reader waits until the editor takes one, or the server is
  stopped. X `a_full_inbox_holds_the_reader_back_and_drops_nothing`.
- **R41** (resolved): a response or timeout is taken only for a request pending from the
  server it came from; R37's messages of servers no longer known are ignored. T
  `one_server_cannot_answer_or_diagnose_for_another`.
- **R43** (resolved): diagnostics are taken only for the sending server's documents, at most
  10 000, messages cut to 4096 characters, counted as kept. T
  `one_server_cannot_answer_or_diagnose_for_another`,
  `diagnostics_are_bounded_in_number_and_length`.
- **R44** (resolved): the title is cut to 24 characters, and control characters in the title
  and the message are written as spaces. U `the_job_is_one_short_line`.
- **R45** (resolved): at most 64 pieces of work per server, the oldest dropped. U
  `work_begun_is_bounded_and_the_latest_shown`.
- **R48** (resolved): a rename's answer is applied only if the requesting buffer's version is
  the one it was asked for; both rename and formatting send the edits made since first. T
  `a_rename_for_text_since_changed_is_not_applied`.
- **R49** (resolved): with `documentChanges`, `changes` is not read. T
  `workspace_edits_are_checked_whole_before_anything_changes`.
- **R50** (resolved): an integer version other than the buffer's document version, or one
  for a file no document holds, refuses the edit. T
  `workspace_edits_are_checked_whole_before_anything_changes`.
- **R51** (resolved): overlapping edits of one list refuse it (and the workspace edit). U
  `overlapping_edits_are_refused`; T
  `workspace_edits_are_checked_whole_before_anything_changes`.
- **R52** (resolved): the root check resolves links in the file's path (its directory's for
  a file that does not exist) and in the root, through the broker's `canonicalize`. T
  `a_link_out_of_the_root_is_outside_it`.
- **R53** (resolved): more than 1000 files or 100 000 edits refuse the edit. T
  `workspace_edits_are_checked_whole_before_anything_changes`.
- **P5** (resolved): completion compares the items' sort keys, borrowed, chooses the 200
  kept in linear time and builds only those. U
  `the_first_200_candidates_by_sort_text_are_kept`.

Found in the third pass of 2026-11-22, by reading the code; the rule stands, the code is
to follow:

- **D8 (R63).** Resolved in part (fourth round): the owner's call (2026-11-22): after each command, once more than 8 servers run, those that have served no buffer for `lsp-idle-server-timeout` seconds (default 600; 0 never) are stopped, the longest idle first, and said (`idle_servers_to_stop`); a buffer that needs one again starts it again. Left: the server is killed rather than sent `shutdown` and `exit`, and the cap of 16 with its question is not built. As found: A server is started per `(language, root)` (`src/lib.rs:1327`)
  with the root the nearest marker (`:1626-1640`), and `lsp_forget` sends `didClose` and
  keeps the server (`:1915-1935`); nothing counts servers or stops an idle one. Visiting a
  file in each of 50 crates of a workspace leaves 50 `rust-analyzer`s running, each
  gigabytes, until `lsp-stop` or quit. Resource exhaustion, not data loss.
