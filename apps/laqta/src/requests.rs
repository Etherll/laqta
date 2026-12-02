//! Requests from the command line, a secondary instance or the native-messaging host.
//! Every one ends in `App::dispatch` or an Upload job; `.sxcu` and `.sxie` files are imported instead.

use std::path::{Path, PathBuf};

use laqta_app::UploadSource;
use laqta_domain::workflow::WorkflowId;
use laqta_domain::{Action, Settings};
use laqta_ipc::Request;

#[derive(Debug)]
pub enum Route {
    Dispatch(Action, Option<WorkflowId>),
    /// An action on a file (`-ImageEditor shot.png`).
    DispatchFile(Action, PathBuf, Option<WorkflowId>),
    Upload(UploadSource, Option<WorkflowId>),
    UploadMany(Vec<PathBuf>),
    ImportUploader(PathBuf),
    ImportEffect(PathBuf),
    /// A ShareX `.sxb` backup.
    ImportBackup(PathBuf),
}

fn has_ext(path: &Path, ext: &str) -> bool {
    path.extension().is_some_and(|x| x.eq_ignore_ascii_case(ext))
}

/// The workflow `-task` names, matched as a hotkey's name is.
fn named<'a>(settings: &'a Settings, workflow: &str) -> Result<&'a laqta_domain::workflow::Workflow, String> {
    settings
        .workflows
        .iter()
        .find(|w| w.name.eq_ignore_ascii_case(workflow.trim()))
        .ok_or_else(|| format!("no workflow named `{workflow}`"))
}

/// `requests` with each run of files to upload as one request, so they are one upload of many files. A file Laqta
/// imports stays a request of its own.
pub fn grouped(requests: Vec<Request>) -> Vec<Request> {
    /// Keep a request under the 1 MiB line limit of `laqta_ipc`, with room for each byte to be escaped as two.
    const MOST: usize = 1000;
    const MOST_BYTES: usize = 256 * 1024;
    let size = |paths: &[PathBuf]| paths.iter().map(|p| p.as_os_str().len() + 1).sum::<usize>();
    let mut out: Vec<Request> = Vec::with_capacity(requests.len());
    for request in requests {
        match (out.pop(), request) {
            (Some(Request::UploadMany(mut paths)), Request::Upload(path))
                if paths.len() < MOST && size(&paths) + path.as_os_str().len() < MOST_BYTES && !imported(&path) =>
            {
                paths.push(path);
                out.push(Request::UploadMany(paths));
            }
            (Some(Request::Upload(first)), Request::Upload(path)) if !imported(&first) && !imported(&path) => {
                out.push(Request::UploadMany(vec![first, path]));
            }
            (last, request) => out.extend(last.into_iter().chain([request])),
        }
    }
    out
}

fn imported(path: &Path) -> bool {
    ["sxcu", "sxie", "sxb"].iter().any(|ext| has_ext(path, ext))
}

/// What a request does. An action runs the first enabled workflow bound to it, as a hotkey does.
pub fn route(request: Request, settings: &Settings) -> Result<Route, String> {
    Ok(match request {
        Request::Action(action) => Route::Dispatch(action, settings.workflow_for_action(action).map(|w| w.id)),
        Request::Workflow(name) => {
            let w = settings
                .workflows
                .iter()
                .find(|w| w.name.eq_ignore_ascii_case(name.trim()))
                .ok_or_else(|| format!("no workflow named `{name}`"))?;
            Route::Dispatch(w.action, Some(w.id))
        }
        Request::Upload(path) if has_ext(&path, "sxcu") => Route::ImportUploader(path),
        Request::Upload(path) if has_ext(&path, "sxie") => Route::ImportEffect(path),
        Request::Upload(path) if has_ext(&path, "sxb") => Route::ImportBackup(path),
        Request::Upload(path) => {
            let path = std::path::absolute(&path).unwrap_or(path);
            Route::Upload(UploadSource::File(path), None)
        }
        Request::UploadMany(paths) => Route::UploadMany(paths.into_iter().map(|path| std::path::absolute(&path).unwrap_or(path)).collect()),
        Request::UploadText(text) => Route::Upload(UploadSource::Text(text), None),
        Request::UploadUrl(url) => Route::Upload(UploadSource::Url(url), None),
        Request::ShortenUrl(url) => Route::Upload(UploadSource::ShortenUrl(url), None),
        Request::ActionFile(action, path) => {
            let workflow = settings.workflow_for_action(action).map(|w| w.id);
            Route::DispatchFile(action, std::path::absolute(&path).unwrap_or(path), workflow)
        }
        Request::UploadWith { workflow, path } => {
            let w = named(settings, &workflow)?;
            Route::Upload(UploadSource::File(std::path::absolute(&path).unwrap_or(path)), Some(w.id))
        }
        Request::UploadUrlWith { workflow, url } => Route::Upload(UploadSource::Url(url), Some(named(settings, &workflow)?.id)),
    })
}

/// Whether a request from another program may run while Laqta has administrator rights. Any program
/// running as the user can send one, so one that names a file or a URL to fetch is refused: it would
/// let that program read through Laqta what only an administrator can. Actions, workflows, text and
/// short links only do what the user could do from the tray.
pub fn allowed_when_elevated(request: &Request) -> bool {
    match request {
        Request::Action(_) | Request::Workflow(_) | Request::UploadText(_) | Request::ShortenUrl(_) => true,
        Request::Upload(_)
        | Request::UploadMany(_)
        | Request::ActionFile(..)
        | Request::UploadWith { .. }
        | Request::UploadUrl(_)
        | Request::UploadUrlWith { .. } => false,
    }
}

/// Whether a request `allowed_when_elevated` lets through would start one of the user's external
/// programs: its workflow runs Perform actions and a program is enabled. Sent by another program
/// while Laqta has administrator rights, that would start the program as administrator without a
/// prompt, so it is refused too.
pub fn starts_programs(request: &Request, settings: &Settings) -> bool {
    let workflow = match request {
        Request::Action(action) => settings.workflow_for_action(*action).map(|w| w.id),
        Request::Workflow(name) => match named(settings, name) {
            Ok(w) => Some(w.id),
            Err(_) => return false,
        },
        _ => return false,
    };
    settings.actions.iter().any(|a| a.enabled)
        && settings.task_settings(workflow).after_capture.contains(laqta_domain::workflow::AfterCaptureTasks::PERFORM_ACTIONS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_sent_together_are_one_request() {
        let up = |name: &str| Request::Upload(name.into());
        let many = |names: &[&str]| Request::UploadMany(names.iter().map(PathBuf::from).collect());
        let text = Request::UploadText("t".into());
        assert_eq!(grouped(vec![up("a")]), [up("a")]);
        assert_eq!(
            grouped(vec![up("a"), up("b"), up("c"), text.clone(), up("d"), up("x.sxcu"), up("e"), up("f")]),
            [many(&["a", "b", "c"]), text, up("d"), up("x.sxcu"), many(&["e", "f"])]
        );
        let lots = grouped((0..2500).map(|n| up(&n.to_string())).collect());
        assert!(lots.iter().all(|request| matches!(request, Request::UploadMany(paths) if paths.len() <= 1000)));
        let sent: usize = lots.iter().map(|request| if let Request::UploadMany(paths) = request { paths.len() } else { 0 }).sum();
        assert_eq!(sent, 2500);
        // Long paths make a group of fewer files, so its line stays under the limit.
        let long = |n: usize| up(&format!("/{}/{n}", "d".repeat(1100)));
        let lots = grouped((0..1000).map(long).collect());
        assert!(lots.len() > 1);
        for request in &lots {
            let bytes: usize = match request {
                Request::UploadMany(paths) => paths.iter().map(|p| p.as_os_str().len() * 2 + 1).sum(),
                other => panic!("{other:?}"),
            };
            assert!(bytes < 1024 * 1024, "{bytes}");
        }
        let sent: usize = lots.iter().map(|request| if let Request::UploadMany(paths) = request { paths.len() } else { 0 }).sum();
        assert_eq!(sent, 1000);
    }

    #[test]
    fn a_request_whose_workflow_runs_an_enabled_program_starts_programs() {
        use laqta_domain::workflow::{AfterCaptureTasks, ExternalAction};
        let mut s = settings();
        let request = Request::Workflow("Region to Imgur".into());
        assert!(!starts_programs(&request, &s), "no program configured");
        s.actions.push(ExternalAction { name: "x".into(), program: "x.exe".into(), enabled: true, ..Default::default() });
        assert!(!starts_programs(&request, &s), "Perform actions is off");
        s.workflows[0].patch.after_capture = Some(AfterCaptureTasks::PERFORM_ACTIONS);
        assert!(starts_programs(&request, &s));
        assert!(starts_programs(&Request::Action(Action::RectangleRegion), &s), "the action runs the same workflow");
        assert!(!starts_programs(&Request::UploadText("hi".into()), &s));
        s.actions[0].enabled = false;
        assert!(!starts_programs(&request, &s), "the only program is off");
    }

    #[test]
    fn an_elevated_copy_refuses_requests_that_name_files_or_urls_to_fetch() {
        assert!(allowed_when_elevated(&Request::Action(Action::RectangleRegion)));
        assert!(allowed_when_elevated(&Request::Workflow("Region".into())));
        assert!(allowed_when_elevated(&Request::UploadText("hi".into())));
        assert!(allowed_when_elevated(&Request::ShortenUrl("https://example.com".into())));
        assert!(!allowed_when_elevated(&Request::Upload("C:/Windows/System32/config/SAM".into())));
        assert!(!allowed_when_elevated(&Request::ActionFile(Action::ImageEditor, "a.png".into())));
        assert!(!allowed_when_elevated(&Request::UploadWith { workflow: "x".into(), path: "a.png".into() }));
        assert!(!allowed_when_elevated(&Request::UploadUrl("file:///C:/secret".into())));
        assert!(!allowed_when_elevated(&Request::UploadUrlWith { workflow: "x".into(), url: "file:///C:/secret".into() }));
    }
    use laqta_domain::workflow::{TaskSettingsPatch, Workflow};

    fn settings() -> Settings {
        let mut s = Settings::default_for("/p".into());
        s.workflows = vec![Workflow {
            id: WorkflowId(7),
            name: "Region to Imgur".into(),
            action: Action::RectangleRegion,
            hotkey: None,
            enabled: true,
            patch: TaskSettingsPatch::default(),
        }];
        s
    }

    #[test]
    fn cli_routes_requests() {
        let s = settings();
        assert!(matches!(
            route(Request::Action(Action::RectangleRegion), &s),
            Ok(Route::Dispatch(Action::RectangleRegion, Some(WorkflowId(7))))
        ));
        assert!(matches!(route(Request::Action(Action::PrintScreen), &s), Ok(Route::Dispatch(Action::PrintScreen, None))));
        assert!(matches!(
            route(Request::Workflow("region to imgur".into()), &s),
            Ok(Route::Dispatch(Action::RectangleRegion, Some(WorkflowId(7))))
        ));
        assert!(route(Request::Workflow("nope".into()), &s).is_err());
        assert!(matches!(route(Request::Upload("/a/b.SXCU".into()), &s), Ok(Route::ImportUploader(_))));
        assert!(matches!(route(Request::Upload("/a/b.sxie".into()), &s), Ok(Route::ImportEffect(_))));
        assert!(matches!(route(Request::Upload("/a/b.sxb".into()), &s), Ok(Route::ImportBackup(_))));
        let png = if cfg!(windows) { r"C:\a\b.png" } else { "/a/b.png" };
        assert!(matches!(route(Request::Upload(png.into()), &s), Ok(Route::Upload(UploadSource::File(p), None)) if p == Path::new(png)));
        assert!(matches!(route(Request::ShortenUrl("https://x".into()), &s), Ok(Route::Upload(UploadSource::ShortenUrl(_), None))));
        assert!(matches!(route(Request::UploadText("hi".into()), &s), Ok(Route::Upload(UploadSource::Text(_), None))));
        let url = Request::UploadUrlWith { workflow: "region to imgur".into(), url: "https://x/y.png".into() };
        assert!(matches!(route(url, &s), Ok(Route::Upload(UploadSource::Url(u), Some(WorkflowId(7)))) if u == "https://x/y.png"));
        assert!(route(Request::UploadUrlWith { workflow: "nope".into(), url: "https://x".into() }, &s).is_err());
    }
}
