//! The task events as log lines. Text that was read and links that were made don't belong in a log people attach
//! to bug reports: a QR code can hold a password, a deletion link deletes the upload.

use laqta_ports::TaskEvent;

/// The event for a log line, with what it read and the links it made left out.
pub fn describe(event: &TaskEvent) -> String {
    let name = match event {
        TaskEvent::TextFound { step, text, .. } => {
            return format!("TextFound {{ id: {:?}, step: {step:?}, characters: {} }}", event.id(), text.chars().count());
        }
        TaskEvent::Uploaded { .. } => "Uploaded",
        TaskEvent::Shortened { .. } => "Shortened",
        TaskEvent::UrlCopied { .. } => "UrlCopied",
        TaskEvent::UrlOpened { .. } => "UrlOpened",
        TaskEvent::Shared { .. } => "Shared",
        TaskEvent::ShowUrl { .. } => "ShowUrl",
        // A reason can quote the link that failed, with a key in its query.
        other => return hide_links(&format!("{other:?}")),
    };
    format!("{name} {{ id: {:?} }}", event.id())
}

/// `text` with every http(s) link in it replaced by `<link>`. A link ends at white space, a quote or a bracket.
fn hide_links(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("http://").into_iter().chain(rest.find("https://")).min() {
        out.push_str(&rest[..at]);
        let link = &rest[at..];
        let end = link.find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ')' | ']' | '>' | '\\')).unwrap_or(link.len());
        out.push_str("<link>");
        rest = &link[end..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use laqta_ports::TaskId;

    use super::*;

    #[test]
    fn a_reason_keeps_its_links_out_of_the_log() {
        let id = TaskId(1);
        let reason = || "error sending request for url (https://h.example/up?key=SECRET): timed out".to_owned();
        for event in [
            TaskEvent::StepFailed { id, step: "upload", reason: reason() },
            TaskEvent::UploadRetry { id, attempt: 2, reason: reason() },
            TaskEvent::CopyFailed { id, reason: format!("see http://x/?t=SECRET and {}", reason()) },
        ] {
            let line = describe(&event);
            assert!(!line.contains("SECRET") && line.contains("<link>") && line.contains("timed out"), "{line}");
        }
    }

    #[test]
    fn describe_leaves_read_text_and_links_out() {
        let id = TaskId(1);
        let secret = || "SECRET".to_owned();
        let events = [
            TaskEvent::TextFound { id, step: "qr", text: secret() },
            TaskEvent::Uploaded {
                id,
                url: secret(),
                thumbnail_url: Some(secret()),
                deletion_url: Some(secret()),
                path: None,
                file_name: secret(),
            },
            TaskEvent::Shortened { id, url: secret() },
            TaskEvent::UrlCopied { id, text: secret() },
            TaskEvent::UrlOpened { id, url: secret() },
            TaskEvent::Shared { id, url: secret() },
            TaskEvent::ShowUrl { id, url: secret(), qr: true },
        ];
        for event in events {
            let line = describe(&event);
            assert!(line.contains("TaskId(1)") && !line.contains("SECRET"), "{line}");
        }
        assert_eq!(describe(&TaskEvent::Copied { id }), "Copied { id: TaskId(1) }");
    }
}
