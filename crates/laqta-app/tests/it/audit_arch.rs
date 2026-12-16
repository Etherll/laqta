#![allow(clippy::disallowed_methods, clippy::disallowed_types, clippy::unwrap_used)]

//! Architecture check: ADR 020 says each tool run is wrapped in `catch_unwind`, so a panic
//! becomes an error instead of unwinding out of `dispatch`. This plants a panicking port behind a
//! tool route (`Action::MouseHighlighter`) and expects `dispatch` to return `AppError::Panic`.

use std::panic::AssertUnwindSafe;
use std::sync::Arc;

use futures_lite::FutureExt;
use futures_lite::future::block_on;
use laqta_app::{App, Ports};
use laqta_domain::{Action, Settings};
use laqta_ports::{AppError, PointerHighlighter, PortError};

#[derive(Debug)]
struct PanickingHighlighter;

impl PointerHighlighter for PanickingHighlighter {
    fn set_enabled(&self, _on: bool) -> Result<(), PortError> {
        panic!("planted panic in a tool route")
    }
    fn is_enabled(&self) -> bool {
        panic!("planted panic in a tool route")
    }
}

fn ports() -> Ports {
    Ports { highlighter: Arc::new(PanickingHighlighter), ..Ports::fakes() }
}

#[test]
fn audit_bug_tool_route_not_unwind_guarded() {
    let app = App::new(ports(), Settings::default());
    // Catch here so the test reports a clean assertion failure instead of a raw panic.
    let outcome = block_on(AssertUnwindSafe(app.dispatch(Action::MouseHighlighter, None)).catch_unwind());
    match outcome {
        Ok(Err(AppError::Panic(_))) => {}
        Ok(other) => panic!("expected AppError::Panic, got {other:?}"),
        Err(_) => panic!("the tool route's panic unwound out of dispatch (no catch_unwind, ADR 020)"),
    }
}
