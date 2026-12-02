//! The file types the uploads name: the content type a remote upload sends for a file's extension, and the
//! extension a download takes when its URL ends in none.

/// One file type. `names_download` marks the extension a download of this type is named with, so each content
/// type has at most one; `jpeg` and `m4v` are read as their types but never written.
struct FileType {
    extension: &'static str,
    mime: &'static str,
    names_download: bool,
}

const TYPES: &[FileType] = &[
    FileType { extension: "png", mime: "image/png", names_download: true },
    FileType { extension: "jpg", mime: "image/jpeg", names_download: true },
    FileType { extension: "jpeg", mime: "image/jpeg", names_download: false },
    FileType { extension: "gif", mime: "image/gif", names_download: true },
    FileType { extension: "webp", mime: "image/webp", names_download: true },
    FileType { extension: "bmp", mime: "image/bmp", names_download: true },
    FileType { extension: "svg", mime: "image/svg+xml", names_download: false },
    FileType { extension: "txt", mime: "text/plain", names_download: false },
    FileType { extension: "log", mime: "text/plain", names_download: false },
    FileType { extension: "md", mime: "text/plain", names_download: false },
    FileType { extension: "html", mime: "text/html", names_download: false },
    FileType { extension: "htm", mime: "text/html", names_download: false },
    FileType { extension: "pdf", mime: "application/pdf", names_download: false },
    FileType { extension: "mp4", mime: "video/mp4", names_download: true },
    FileType { extension: "m4v", mime: "video/mp4", names_download: false },
    FileType { extension: "webm", mime: "video/webm", names_download: true },
    FileType { extension: "mkv", mime: "video/x-matroska", names_download: false },
    FileType { extension: "mov", mime: "video/quicktime", names_download: false },
    FileType { extension: "mp3", mime: "audio/mpeg", names_download: false },
    FileType { extension: "wav", mime: "audio/wav", names_download: false },
    FileType { extension: "zip", mime: "application/zip", names_download: false },
];

/// The content type of a file with this extension, in any case. `None` for a type the uploads do not know.
#[cfg(feature = "host-s3")]
pub(crate) fn mime_for_extension(extension: &str) -> Option<&'static str> {
    TYPES.iter().find(|file| file.extension.eq_ignore_ascii_case(extension)).map(|file| file.mime)
}

/// The extension a download of this content type is named with, when its URL ends in none.
pub(crate) fn download_extension(mime: &str) -> Option<&'static str> {
    TYPES.iter().find(|file| file.names_download && file.mime == mime).map(|file| file.extension)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_download_is_named_by_the_usual_extension_of_its_type() {
        assert_eq!(download_extension("image/jpeg"), Some("jpg"));
        assert_eq!(download_extension("video/mp4"), Some("mp4"));
        assert_eq!(download_extension("image/bmp"), Some("bmp"));
        assert_eq!(download_extension("text/html"), None);
    }

    #[cfg(feature = "host-s3")]
    #[test]
    fn an_extension_in_any_case_reads_its_type() {
        assert_eq!(mime_for_extension("JPEG"), Some("image/jpeg"));
        assert_eq!(mime_for_extension("m4v"), Some("video/mp4"));
        assert_eq!(mime_for_extension("exe"), None);
    }
}
