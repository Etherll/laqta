//! The crate's integration tests as one binary: each file directly under `tests/` would link its own.

mod archive;
mod audit_integration;
mod audit_upload;
mod history;
mod history_lookup;
mod legacy;
mod paths;
mod record_task_events;
mod settings_store;
mod watch;
