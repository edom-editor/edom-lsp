//! Grants (P-16, SEC-0069): core features run only their own programs; a Lisp package runs
//! only what the owner allowed, asked in the minibuffer and answered only by a typed key;
//! what is allowed always is kept in a sealed file. And the owner's init file: a change is
//! reported once the seal is in (SEC-0072).
//!
//! The tests of edom's `core/tests/grants.rs` that need this package's code, moved here when
//! the packages left the edom repository (decision 0182).

use edom_api::host::Host;
use std::sync::Arc;

use edom_lsp::Lsp;

use edom_core::{
    Editor, FakePiped, MemFs, MemProcesses, Principal, ProcessCommand, ProcessErrorKind,
};

fn files() -> Arc<MemFs> {
    let fs = Arc::new(MemFs::new());
    fs.set_home_dir("/home/me");
    fs.set_current_dir("/home/me");
    fs.add_dir("/home/me/edom");
    fs
}

fn editor(fs: &Arc<MemFs>) -> (Editor, Arc<MemProcesses>) {
    let mut ed = Editor::new();
    ed.set_file_system(fs.clone());
    let processes = Arc::new(MemProcesses::new());
    processes.piped_program("curl", |_| FakePiped::cat());
    ed.set_process_runner(processes.clone());
    (ed, processes)
}

// spec: packages-system/packages#R15, security/broker#R11, security/grants-trust#R3
// spec: security/principals#R4
// spec: platform/processes#R57, platform/processes#R70
#[test]
fn a_core_feature_runs_only_its_own_programs() {
    let (mut ed, processes) = editor(&files());
    // A package's programs are its manifest's and its settings' (the lsp package).
    ed.register_package(edom_api::host::native(edom_lsp::package()));
    let refused = ed
        .start_process(&ProcessCommand::new("curl"), &Principal::Core("edom-lsp"))
        .unwrap_err();
    assert_eq!(refused.kind, ProcessErrorKind::Denied);
    assert!(refused
        .message
        .contains("the core (edom-lsp) may not run curl"));
    assert_eq!(processes.pipe_count(), 0);
    // Nothing is asked: a feature's list is its settings, not a question.
    assert!(!ed.grant_question_pending());
    // Giving the package a server grants nothing (decision 0101).
    let mut servers = ed.api().lsp_servers().to_vec();
    servers[0].commands = vec![vec!["/opt/bin/curl".to_owned()]];
    ed.api().set_lsp_servers(servers);
    assert!(ed
        .start_process(&ProcessCommand::new("curl"), &Principal::Core("edom-lsp"))
        .is_err());
}
