//! The functions of the language client that its users' code calls, exported to the
//! registry by their upstream names (edom decision 0184, docs/spec/packages/lsp.md R65 to
//! R68): eglot's, whose model of one server per language and project this package follows,
//! and lsp-mode's, whose command names it keeps. Each acts on the current buffer and only
//! reads what the package already keeps of its server.

use edom_api::{here, Ed, Effect, Function, Value, WireError, BAD_INPUT};

use crate::Lsp;

/// Refuse arguments: these take none of upstream's optional ones.
fn no_arguments(name: &str, args: &[Value]) -> Result<(), WireError> {
    match args.iter().all(Value::is_nil) {
        true => Ok(()),
        false => Err(WireError::new(
            BAD_INPUT,
            format!("{name}: its arguments are not supported here"),
        )),
    }
}

pub(crate) fn define(ed: &mut Ed) -> Result<(), WireError> {
    ed.define_function(
        Function::new(
            "eglot-current-server",
            "The language server of the current buffer, or nil when it has none: a list of \
             the program that runs the server and the root of the project it serves, \
             (\"rust-analyzer\" \"/home/me/proj\"). eglot's value is an object; this one is \
             data, and like eglot's it is non-nil exactly when a server serves the buffer.",
            here!(),
        )
        .effect(Effect::Pure)
        .run(|ed, args| {
            no_arguments("eglot-current-server", args)?;
            let buffer = ed.current_buffer();
            let Some((program, _)) = ed.lsp_server_status(buffer) else {
                return Ok(Value::nil());
            };
            let program = program.to_owned();
            let root = ed
                .lsp_server_root(buffer)
                .map(|r| r.to_string_lossy().into_owned())
                .unwrap_or_default();
            Ok(Value::List(vec![Value::Str(program), Value::Str(root)]))
        }),
    )?;
    ed.define_function(
        Function::new(
            "eglot-managed-p",
            "Whether a language server serves the current buffer: t once the buffer is \
             attached to one (starting or ready), nil otherwise.",
            here!(),
        )
        .effect(Effect::Pure)
        .run(|ed, args| {
            no_arguments("eglot-managed-p", args)?;
            let buffer = ed.current_buffer();
            Ok(Value::Bool(ed.lsp_attached(buffer)))
        }),
    )?;
    ed.define_function(
        Function::new(
            "lsp-workspace-root",
            "The root of the project the current buffer's language server serves, as an \
             absolute directory name without a trailing slash, or nil when no server serves \
             it. lsp-mode's PATH argument is not taken.",
            here!(),
        )
        .effect(Effect::Pure)
        .run(|ed, args| {
            no_arguments("lsp-workspace-root", args)?;
            let buffer = ed.current_buffer();
            Ok(ed
                .lsp_server_root(buffer)
                .map_or_else(Value::nil, |r| Value::Str(r.to_string_lossy().into_owned())))
        }),
    )
}
