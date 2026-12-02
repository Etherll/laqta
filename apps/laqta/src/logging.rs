use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{EnvFilter, fmt};

/// Daily log files kept.
const LOGS_KEPT: usize = 14;

/// A file a day in `dir`, which removes the oldest ones past `LOGS_KEPT`.
fn appender(dir: &std::path::Path) -> Result<tracing_appender::rolling::RollingFileAppender, tracing_appender::rolling::InitError> {
    tracing_appender::rolling::Builder::new()
        .rotation(tracing_appender::rolling::Rotation::DAILY)
        .filename_prefix("laqta.log")
        .max_log_files(LOGS_KEPT)
        .build(dir)
}

/// stderr plus a daily-rolling file in `dir` (when there is one), and a panic hook that logs the
/// message and backtrace. Keep the returned guard alive to flush the file writer.
pub fn init(dir: Option<std::path::PathBuf>) -> Option<tracing_appender::non_blocking::WorkerGuard> {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let mut file_error = None;
    let (file_layer, guard) = match dir.as_ref().map(|d| (d, std::fs::create_dir_all(d))) {
        Some((d, Ok(()))) => match appender(d) {
            Ok(appender) => {
                let (writer, guard) = tracing_appender::non_blocking(appender);
                (Some(fmt::layer().with_ansi(false).with_writer(writer)), Some(guard))
            }
            Err(error) => {
                file_error = Some(error.to_string());
                (None, None)
            }
        },
        Some((_, Err(error))) => {
            file_error = Some(error.to_string());
            (None, None)
        }
        None => (None, None),
    };
    let _ = tracing_subscriber::registry().with(filter).with(fmt::layer().with_writer(std::io::stderr)).with(file_layer).try_init();
    if let Some(error) = file_error {
        tracing::warn!(%error, "no log file this run: the log goes to stderr only");
    }
    std::panic::set_hook(Box::new(|info| {
        let backtrace = std::backtrace::Backtrace::force_capture();
        tracing::error!("panic: {info}\n{backtrace}");
    }));
    guard
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn the_oldest_logs_go_and_other_files_stay() {
        let dir = tempfile::tempdir().unwrap();
        for day in 1..=20 {
            std::fs::write(dir.path().join(format!("laqta.log.2020-01-{day:02}")), "x").unwrap();
        }
        std::fs::write(dir.path().join("notes.txt"), "mine").unwrap();
        drop(appender(dir.path()).unwrap());
        let names = || std::fs::read_dir(dir.path()).unwrap().map(|entry| entry.unwrap().file_name().into_string().unwrap());
        assert_eq!(names().filter(|name| name.starts_with("laqta.log.")).count(), LOGS_KEPT);
        assert!(names().any(|name| name == "notes.txt"));
    }
}
