//! Streaming downloads with path-traversal-safe filenames (§21.3, §23.5).
//!
//! Downloads stream to disk rather than buffering: a 2 GB file must not become 2 GB of
//! RSS. Filenames come from the server, which makes them hostile input — the sanitizer
//! below is the only thing between `Content-Disposition: filename="../../.ssh/authorized_keys"`
//! and a very bad day.

use crate::fetch::{Cancel, FetchError, FetchRequest, HttpClient};
use futures_util::StreamExt;
use std::path::{Path, PathBuf};
use tokio::io::AsyncWriteExt;
use url::Url;

/// Progress for the status line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadProgress {
    pub received: u64,
    pub total: Option<u64>,
    pub path: PathBuf,
}

impl DownloadProgress {
    #[must_use]
    pub fn percent(&self) -> Option<u8> {
        let total = self.total?;
        if total == 0 {
            return None;
        }
        Some(((self.received.min(total) * 100) / total) as u8)
    }
}

/// A completed download.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Download {
    pub url: Url,
    pub path: PathBuf,
    pub bytes: u64,
    pub content_type: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum DownloadError {
    #[error(transparent)]
    Fetch(#[from] FetchError),
    #[error("could not write to {path}: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("the server returned {status}")]
    BadStatus { status: u16 },
    #[error("no safe filename could be derived for this download")]
    NoFilename,
}

/// Strip everything that could make a server-supplied name escape the download directory.
///
/// The rules, in order: take only the final path component (defeats `../` and absolute
/// paths), drop control characters and separators, refuse the special names `.` and `..`,
/// refuse leading dots (hidden files), cap the length, and fall back to a generic name if
/// nothing usable survives.
#[must_use]
pub fn sanitize_filename(raw: &str) -> Option<String> {
    // Any path structure at all is discarded — only the last component can survive.
    let last = raw.rsplit(['/', '\\']).next().unwrap_or(raw);

    let cleaned: String = last
        .chars()
        .filter(|c| {
            !c.is_control()
                && !matches!(
                    c,
                    '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\0'
                )
        })
        .collect();
    let cleaned = cleaned.trim().trim_matches('.').trim().to_string();

    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        return None;
    }
    // Windows reserved device names, which are hazardous on any platform to write.
    const RESERVED: &[&str] = &[
        "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
        "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
    ];
    let stem = cleaned.split('.').next().unwrap_or("").to_ascii_lowercase();
    if RESERVED.contains(&stem.as_str()) {
        return Some(format!("download-{cleaned}"));
    }

    // Cap length while preserving the extension, which is what makes the file openable.
    const MAX: usize = 120;
    if cleaned.len() <= MAX {
        return Some(cleaned);
    }
    let (stem, ext) = match cleaned.rfind('.') {
        Some(i) if cleaned.len() - i <= 12 => (&cleaned[..i], &cleaned[i..]),
        _ => (cleaned.as_str(), ""),
    };
    let keep = MAX.saturating_sub(ext.len());
    let mut truncated: String = stem.chars().take(keep).collect();
    truncated.push_str(ext);
    Some(truncated)
}

/// Work out a filename from `Content-Disposition`, then the URL path, then a fallback.
#[must_use]
pub fn filename_for(url: &Url, content_disposition: Option<&str>) -> String {
    if let Some(cd) = content_disposition {
        if let Some(name) = parse_content_disposition(cd).and_then(|n| sanitize_filename(&n)) {
            return name;
        }
    }
    if let Some(seg) = url.path_segments().and_then(std::iter::Iterator::last) {
        // Percent-decoded, because `%2F` is a separator in disguise.
        let decoded = percent_encoding::percent_decode_str(seg).decode_utf8_lossy();
        if let Some(name) = sanitize_filename(&decoded) {
            return name;
        }
    }
    url.host_str()
        .map_or_else(|| "download".to_string(), |h| format!("{h}-download"))
}

/// Extract the filename from a `Content-Disposition` header, preferring RFC 5987's
/// `filename*` form so non-ASCII names survive.
#[must_use]
pub fn parse_content_disposition(header: &str) -> Option<String> {
    for part in header.split(';') {
        let part = part.trim();
        if let Some(v) = part
            .strip_prefix("filename*=")
            .or_else(|| part.strip_prefix("filename*="))
        {
            // `UTF-8''na%C3%AFve.pdf`
            let v = v.trim();
            let payload = v.rsplit("''").next().unwrap_or(v);
            let decoded = percent_encoding::percent_decode_str(payload).decode_utf8_lossy();
            if !decoded.is_empty() {
                return Some(decoded.into_owned());
            }
        }
    }
    for part in header.split(';') {
        let part = part.trim();
        if let Some(v) = part.strip_prefix("filename=") {
            let v = v.trim().trim_matches('"');
            if !v.is_empty() {
                return Some(v.to_string());
            }
        }
    }
    None
}

/// Resolve collisions by inserting ` (2)`, ` (3)`, … before the extension.
#[must_use]
pub fn unique_path(dir: &Path, filename: &str) -> PathBuf {
    let candidate = dir.join(filename);
    if !candidate.exists() {
        return candidate;
    }
    let (stem, ext) = match filename.rfind('.') {
        Some(i) if i > 0 => (&filename[..i], &filename[i..]),
        _ => (filename, ""),
    };
    for n in 2..10_000u32 {
        let c = dir.join(format!("{stem} ({n}){ext}"));
        if !c.exists() {
            return c;
        }
    }
    dir.join(format!("{stem}-{}{ext}", std::process::id()))
}

/// Download `url` into `dir`, streaming to disk.
pub async fn download(
    client: &HttpClient,
    url: Url,
    dir: &Path,
    referrer: Option<Url>,
    cancel: &Cancel,
    mut progress: impl FnMut(DownloadProgress),
) -> Result<Download, DownloadError> {
    std::fs::create_dir_all(dir).map_err(|source| DownloadError::Io {
        path: dir.display().to_string(),
        source,
    })?;

    // A HEAD-like probe is not worth a round trip; fetch and stream directly. The client's
    // own guards do not apply to downloads, which are expected to be large, so this path
    // streams rather than going through `HttpClient::fetch`.
    let mut req = FetchRequest::get(url.clone());
    req.referrer = referrer;
    req.cache_mode = crate::cache::CacheMode::Bypass;

    let resp = client.raw_stream(&req, cancel).await?;
    if !(200..300).contains(&resp.status) {
        return Err(DownloadError::BadStatus {
            status: resp.status,
        });
    }

    let filename = filename_for(&resp.url, resp.content_disposition.as_deref());
    let path = unique_path(dir, &filename);
    // Write to a temporary name first so an interrupted download never looks complete.
    let temp = path.with_extension(format!(
        "{}.part",
        path.extension()
            .map_or_else(String::new, |e| e.to_string_lossy().into_owned())
    ));

    let mut file = tokio::fs::File::create(&temp)
        .await
        .map_err(|source| DownloadError::Io {
            path: temp.display().to_string(),
            source,
        })?;

    let total = resp.content_length;
    let mut received: u64 = 0;
    let mut stream = resp.stream;
    while let Some(chunk) = stream.next().await {
        if cancel.is_cancelled() {
            drop(file);
            let _ = tokio::fs::remove_file(&temp).await;
            return Err(DownloadError::Fetch(FetchError::Cancelled));
        }
        let chunk =
            chunk.map_err(|e| DownloadError::Fetch(FetchError::Transport(e.to_string())))?;
        file.write_all(&chunk)
            .await
            .map_err(|source| DownloadError::Io {
                path: temp.display().to_string(),
                source,
            })?;
        received += chunk.len() as u64;
        progress(DownloadProgress {
            received,
            total,
            path: path.clone(),
        });
    }
    file.flush().await.map_err(|source| DownloadError::Io {
        path: temp.display().to_string(),
        source,
    })?;
    drop(file);

    tokio::fs::rename(&temp, &path)
        .await
        .map_err(|source| DownloadError::Io {
            path: path.display().to_string(),
            source,
        })?;

    Ok(Download {
        url: resp.url,
        path,
        bytes: received,
        content_type: resp.content_type,
    })
}

#[cfg(test)]
mod tests {
    // Test fixtures are built by string concatenation, where the clarity of `format!`
    // beats a `fold` with `write!`. Naming is looser here too: `d` for a DOM and `f` for
    // a form read better in a twenty-line test than in production code.
    #![allow(
        clippy::format_collect,
        clippy::many_single_char_names,
        clippy::similar_names,
        clippy::cast_possible_wrap,
        clippy::cast_sign_loss
    )]
    use super::*;

    fn u(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn path_traversal_is_defeated() {
        for evil in [
            "../../../etc/passwd",
            "..\\..\\windows\\system32\\config",
            "/etc/shadow",
            "....//....//etc/passwd",
        ] {
            let safe = sanitize_filename(evil);
            if let Some(name) = safe {
                assert!(!name.contains('/'), "{evil:?} produced {name:?}");
                assert!(!name.contains('\\'), "{evil:?} produced {name:?}");
                assert!(!name.starts_with('.'), "{evil:?} produced {name:?}");
                assert_ne!(name, "..");
            }
        }
        assert_eq!(
            sanitize_filename("../../../etc/passwd").as_deref(),
            Some("passwd")
        );
    }

    #[test]
    fn control_characters_and_separators_are_stripped() {
        assert_eq!(
            sanitize_filename("re\u{1b}[2Jport.pdf").as_deref(),
            Some("re[2Jport.pdf")
        );
        assert_eq!(sanitize_filename("a:b*c?.txt").as_deref(), Some("abc.txt"));
    }

    #[test]
    fn empty_and_dot_names_are_refused() {
        assert!(sanitize_filename("").is_none());
        assert!(sanitize_filename(".").is_none());
        assert!(sanitize_filename("..").is_none());
        assert!(sanitize_filename("   ").is_none());
        assert!(sanitize_filename("///").is_none());
    }

    #[test]
    fn hidden_files_cannot_be_created() {
        assert_eq!(sanitize_filename(".bashrc").as_deref(), Some("bashrc"));
        assert_eq!(
            sanitize_filename(".ssh/authorized_keys").as_deref(),
            Some("authorized_keys")
        );
    }

    #[test]
    fn reserved_device_names_are_prefixed() {
        assert_eq!(sanitize_filename("CON").as_deref(), Some("download-CON"));
        assert_eq!(
            sanitize_filename("nul.txt").as_deref(),
            Some("download-nul.txt")
        );
    }

    #[test]
    fn long_names_are_truncated_but_keep_their_extension() {
        let long = format!("{}.pdf", "a".repeat(400));
        let out = sanitize_filename(&long).unwrap();
        assert!(out.len() <= 120);
        assert!(out.ends_with(".pdf"));
    }

    #[test]
    fn unicode_filenames_survive() {
        assert_eq!(
            sanitize_filename("naïve-report.pdf").as_deref(),
            Some("naïve-report.pdf")
        );
        assert_eq!(
            sanitize_filename("所有权.pdf").as_deref(),
            Some("所有权.pdf")
        );
    }

    #[test]
    fn content_disposition_is_parsed() {
        assert_eq!(
            parse_content_disposition("attachment; filename=\"report.pdf\"").as_deref(),
            Some("report.pdf")
        );
        assert_eq!(
            parse_content_disposition("attachment; filename*=UTF-8''na%C3%AFve.pdf").as_deref(),
            Some("naïve.pdf")
        );
        assert_eq!(parse_content_disposition("inline").as_deref(), None);
    }

    #[test]
    fn filename_falls_back_through_the_chain() {
        assert_eq!(
            filename_for(&u("https://a.test/files/report.pdf"), None),
            "report.pdf"
        );
        assert_eq!(
            filename_for(
                &u("https://a.test/files/x"),
                Some("attachment; filename=\"real.zip\"")
            ),
            "real.zip"
        );
        assert_eq!(filename_for(&u("https://a.test/"), None), "a.test-download");
    }

    #[test]
    fn percent_encoded_separators_in_the_url_are_defused() {
        let name = filename_for(&u("https://a.test/x/%2e%2e%2f%2e%2e%2fetc%2fpasswd"), None);
        assert!(!name.contains('/'), "got {name:?}");
    }

    #[test]
    fn collisions_get_numbered() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a.txt"), b"x").unwrap();
        assert_eq!(
            unique_path(d.path(), "a.txt").file_name().unwrap(),
            "a (2).txt"
        );
        std::fs::write(d.path().join("a (2).txt"), b"x").unwrap();
        assert_eq!(
            unique_path(d.path(), "a.txt").file_name().unwrap(),
            "a (3).txt"
        );
        assert_eq!(unique_path(d.path(), "b.txt").file_name().unwrap(), "b.txt");
    }

    #[test]
    fn progress_percentage() {
        let p = DownloadProgress {
            received: 50,
            total: Some(200),
            path: PathBuf::new(),
        };
        assert_eq!(p.percent(), Some(25));
        let p = DownloadProgress {
            received: 50,
            total: None,
            path: PathBuf::new(),
        };
        assert_eq!(p.percent(), None);
        let p = DownloadProgress {
            received: 500,
            total: Some(200),
            path: PathBuf::new(),
        };
        assert_eq!(p.percent(), Some(100));
    }
}
