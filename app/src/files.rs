//! Inline `MEDIA:<path>` file references in Hermes replies, and downloading them straight to the
//! client's Downloads folder (desktop) or `MediaStore.Downloads` (Android).

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::net::Net;

static NEXT_PART: AtomicU64 = AtomicU64::new(1);

/// One `MEDIA:<path>` reference found inside a Markdown text block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MediaRef {
    /// UTF-8 byte range of the whole `MEDIA:...` token in the block's text.
    pub range: Range<usize>,
    /// The file path on the remote Hermes host (quotes stripped).
    pub path: String,
    /// Display filename (the final path component).
    pub name: String,
}

/// Outcome of a completed file download.
#[derive(Clone, Debug)]
pub struct SavedFile {
    /// Final filename saved in Downloads (may include ` (1)` when deduplicated).
    pub filename: String,
    pub bytes: u64,
}

/// Finds non-overlapping `MEDIA:<path>` tokens inside `text`.
///
/// Supports unquoted paths (`MEDIA:/home/user/report.pdf`, `MEDIA:~/notes.md`,
/// `MEDIA:C:\Users\a\b.txt`) and quoted paths with spaces (`MEDIA:"/tmp/my report.pdf"`).
/// When `streaming` is true, a token that runs up to the very end of `text` is held back until
/// another character arrives or the message settles, avoiding partial-path flicker.
pub fn find_media_tokens(text: &str, streaming: bool) -> Vec<MediaRef> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut cursor = 0usize;

    while let Some(rel) = text[cursor..].find("MEDIA:") {
        let start = cursor + rel;
        // Require a word boundary before `MEDIA:` so e.g. `MULTIMEDIA:/foo` is ignored.
        if start > 0 {
            let prev = bytes[start - 1];
            if prev.is_ascii_alphanumeric() || prev == b'_' {
                cursor = start + 6;
                continue;
            }
        }

        let after_tag = start + 6;
        if after_tag >= text.len() {
            break;
        }

        let first = bytes[after_tag];
        let (path_slice, end) = if first == b'"' || first == b'\'' {
            let quote = first;
            let body_start = after_tag + 1;
            let mut body_end = None;
            for (i, &b) in bytes[body_start..].iter().enumerate() {
                if b == quote {
                    body_end = Some(body_start + i);
                    break;
                }
                if b == b'\n' || b == b'\r' {
                    break;
                }
            }
            let Some(close) = body_end else {
                // Unclosed quote: skip past `MEDIA:` and keep scanning (or wait while streaming).
                cursor = after_tag;
                continue;
            };
            (&text[body_start..close], close + 1)
        } else {
            let mut end = after_tag;
            while end < text.len() {
                let b = bytes[end];
                if b.is_ascii_whitespace() || matches!(b, b'"' | b'\'' | b'<' | b'>' | b'`') {
                    break;
                }
                end += 1;
            }
            let raw = &text[after_tag..end];
            let trimmed = trim_trailing_punctuation(raw);
            let actual_end = after_tag + trimmed.len();
            if streaming && end == text.len() {
                // Token is still at the live streaming frontier; wait for whitespace/punctuation or settle.
                break;
            }
            (trimmed, actual_end)
        };

        if let Some(name) = valid_media_filename(path_slice) {
            out.push(MediaRef {
                range: start..end,
                path: path_slice.to_owned(),
                name,
            });
            cursor = end;
        } else {
            cursor = after_tag;
        }
    }

    out
}

/// Strips sentence-ending punctuation (`.`, `,`, `;`, `:`, `!`, `?`) and unmatched closing
/// brackets (`)`, `]`, `}`) from an unquoted path while preserving balanced parentheses inside
/// filenames like `/tmp/report(1).pdf`.
fn trim_trailing_punctuation(mut s: &str) -> &str {
    loop {
        let Some(last) = s.chars().last() else { break };
        let drop = match last {
            '.' | ',' | ';' | ':' | '!' | '?' => true,
            ')' => s.matches(')').count() > s.matches('(').count(),
            ']' => s.matches(']').count() > s.matches('[').count(),
            '}' => s.matches('}').count() > s.matches('{').count(),
            _ => false,
        };
        if drop {
            s = &s[..s.len() - last.len_utf8()];
        } else {
            break;
        }
    }
    s
}

/// Checks that `path` looks like an absolute (or `~/`) file path and returns its filename.
fn valid_media_filename(path: &str) -> Option<String> {
    let b = path.as_bytes();
    let is_abs = path.starts_with('/')
        || path.starts_with("~/")
        || path.starts_with("~\\")
        || (b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/'));
    if !is_abs || path.ends_with('/') || path.ends_with('\\') {
        return None;
    }
    let name = path.rsplit(['/', '\\']).next()?;
    if name.is_empty() || name == "." || name == ".." {
        return None;
    }
    Some(name.to_owned())
}

/// Picks a `rune-kit` file glyph for `filename` based on its extension.
pub fn file_icon(filename: &str) -> &'static rune::Icon {
    let ext = filename.rsplit('.').next().filter(|_| filename.contains('.')).unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "svg" | "ico" | "avif" | "heic" | "tif" | "tiff" => {
            &rune_kit::glyphs::FILE_IMAGE
        }
        "rs" | "py" | "js" | "mjs" | "cjs" | "ts" | "tsx" | "jsx" | "go" | "c" | "h" | "cc" | "cpp" | "hpp"
        | "java" | "kt" | "kts" | "swift" | "rb" | "php" | "sh" | "bash" | "zsh" | "fish" | "ps1" | "bat"
        | "cmd" | "sql" | "html" | "htm" | "css" | "scss" | "sass" | "less" | "vue" | "svelte" | "lua" | "zig"
        | "ex" | "exs" | "erl" | "hs" | "ml" | "r" | "dart" | "scala" | "cs" | "fs" | "dockerfile" => {
            &rune_kit::glyphs::FILE_CODE
        }
        "txt" | "md" | "markdown" | "rst" | "org" | "json" | "jsonl" | "yaml" | "yml" | "toml" | "xml" | "csv"
        | "tsv" | "ini" | "conf" | "cfg" | "log" | "pdf" | "doc" | "docx" | "rtf" | "odt" | "tex" | "epub" => {
            &rune_kit::glyphs::FILE_TEXT
        }
        _ => &rune_kit::glyphs::FILE,
    }
}

/// Formats a byte count for completion popups (`12 KB`, `3.4 MB`).
pub fn format_size(n: u64) -> String {
    if n >= 1024 * 1024 {
        format!("{:.1} MB", n as f64 / (1024.0 * 1024.0))
    } else if n >= 1024 {
        format!("{} KB", n.div_ceil(1024))
    } else {
        format!("{n} B")
    }
}

/// Picks an unused filename in `dir`: `report.pdf`, then `report (1).pdf`, `report (2).pdf`, …
pub fn unique_dest(dir: &Path, filename: &str) -> PathBuf {
    let first = dir.join(filename);
    if !first.exists() {
        return first;
    }
    let (stem, ext) = split_stem_ext(filename);
    for n in 1u32..=9999 {
        let candidate = if ext.is_empty() {
            format!("{stem} ({n})")
        } else {
            format!("{stem} ({n}).{ext}")
        };
        let path = dir.join(candidate);
        if !path.exists() {
            return path;
        }
    }
    let seq = NEXT_PART.fetch_add(1, Ordering::Relaxed);
    dir.join(format!("{stem}-{seq}{}", if ext.is_empty() { String::new() } else { format!(".{ext}") }))
}

fn split_stem_ext(filename: &str) -> (&str, &str) {
    // Keep leading dotfiles like `.bashrc` intact without treating the whole name as an extension.
    match filename.rfind('.') {
        Some(dot) if dot > 0 => (&filename[..dot], &filename[dot + 1..]),
        _ => (filename, ""),
    }
}

/// The user's Downloads folder on desktop platforms.
#[cfg(not(target_os = "android"))]
pub fn downloads_dir() -> Result<PathBuf, String> {
    if cfg!(windows) {
        let home = std::env::var_os("USERPROFILE")
            .map(PathBuf::from)
            .or_else(|| {
                let drive = std::env::var_os("HOMEDRIVE")?;
                let path = std::env::var_os("HOMEPATH")?;
                let mut p = PathBuf::from(drive);
                p.push(path);
                Some(p)
            })
            .ok_or("Couldn't locate your Downloads folder")?;
        return Ok(home.join("Downloads"));
    }

    if let Some(dir) = std::env::var_os("XDG_DOWNLOAD_DIR").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(dir));
    }

    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or("Couldn't locate your Downloads folder")?;

    if cfg!(target_os = "linux") {
        let cfg_home = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config"));
        if let Ok(text) = std::fs::read_to_string(cfg_home.join("user-dirs.dirs"))
            && let Some(dir) = parse_xdg_download_dir(&text, &home)
        {
            return Ok(dir);
        }
    }

    Ok(home.join("Downloads"))
}

fn parse_xdg_download_dir(contents: &str, home: &Path) -> Option<PathBuf> {
    for line in contents.lines() {
        let line = line.trim();
        let Some(rest) = line.strip_prefix("XDG_DOWNLOAD_DIR=") else { continue };
        let val = rest.trim().trim_matches('"');
        if let Some(rel) = val.strip_prefix("$HOME/") {
            return Some(home.join(rel));
        }
        if val == "$HOME" {
            return Some(home.to_path_buf());
        }
        if val.starts_with('/') {
            return Some(PathBuf::from(val));
        }
    }
    None
}

/// Downloads `remote_path` from Hermes straight into the client's Downloads folder.
#[cfg(not(target_os = "android"))]
pub fn download_to_downloads(net: &Net, remote_path: &str, progress: impl FnMut(u8)) -> Result<SavedFile, String> {
    let dir = downloads_dir()?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("Couldn't open Downloads folder: {e}"))?;
    let seq = NEXT_PART.fetch_add(1, Ordering::Relaxed);
    let part = dir.join(format!(".talaria-{}-{seq}.part", std::process::id()));
    let meta = net.download_file(remote_path, &part, progress)?;
    let dest = unique_dest(&dir, &meta.filename);
    if let Err(e) = std::fs::rename(&part, &dest) {
        let _ = std::fs::remove_file(&part);
        return Err(format!("Couldn't save to Downloads: {e}"));
    }
    let filename = dest
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or(meta.filename);
    Ok(SavedFile { filename, bytes: meta.bytes })
}

/// Downloads `remote_path` into app-private storage, then moves it into Android `MediaStore.Downloads`.
#[cfg(target_os = "android")]
pub fn download_to_downloads(net: &Net, remote_path: &str, progress: impl FnMut(u8)) -> Result<SavedFile, String> {
    let staging = PathBuf::from(format!("/data/data/{}/files/downloads", crate::config::ANDROID_PACKAGE));
    std::fs::create_dir_all(&staging).map_err(|e| format!("Couldn't prepare download staging: {e}"))?;
    let seq = NEXT_PART.fetch_add(1, Ordering::Relaxed);
    let part = staging.join(format!("dl-{}-{seq}.part", std::process::id()));
    let meta = net.download_file(remote_path, &part, progress)?;
    let saved_name = crate::android::save_download(&part, &meta.filename, &meta.mime);
    let _ = std::fs::remove_file(&part);
    let filename = saved_name?;
    Ok(SavedFile { filename, bytes: meta.bytes })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_unquoted_and_quoted_media_tokens() {
        let s = r#"Here is MEDIA:/home/user/report.pdf, and also MEDIA:"/tmp/my chart (2026).png"!"#;
        let found = find_media_tokens(s, false);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].path, "/home/user/report.pdf");
        assert_eq!(found[0].name, "report.pdf");
        assert_eq!(&s[found[0].range.clone()], "MEDIA:/home/user/report.pdf");
        assert_eq!(found[1].path, "/tmp/my chart (2026).png");
        assert_eq!(found[1].name, "my chart (2026).png");
        assert_eq!(&s[found[1].range.clone()], r#"MEDIA:"/tmp/my chart (2026).png""#);
    }

    #[test]
    fn preserves_balanced_parens_and_strips_enclosing_parens() {
        let s = "See (MEDIA:/tmp/report(1).pdf) and MEDIA:~/notes/todo.md.";
        let found = find_media_tokens(s, false);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].path, "/tmp/report(1).pdf");
        assert_eq!(found[0].name, "report(1).pdf");
        assert_eq!(found[1].path, "~/notes/todo.md");
        assert_eq!(found[1].name, "todo.md");
    }

    #[test]
    fn ignores_non_paths_directories_and_mid_word() {
        let s = "MULTIMEDIA:/tmp/a.pdf MEDIA:relative.txt MEDIA:/tmp/dir/ MEDIA:https://example.com/a.pdf";
        assert!(find_media_tokens(s, false).is_empty());
    }

    #[test]
    fn streaming_holds_back_incomplete_trailing_token() {
        let partial = "Here is MEDIA:/home/user/rep";
        assert!(find_media_tokens(partial, true).is_empty());
        assert_eq!(find_media_tokens(partial, false).len(), 1);

        let complete = "Here is MEDIA:/home/user/report.pdf and more";
        assert_eq!(find_media_tokens(complete, true).len(), 1);
    }

    #[test]
    fn parses_xdg_user_dirs() {
        let cfg = "# comment\nXDG_DOWNLOAD_DIR=\"$HOME/Descargas\"\n";
        assert_eq!(parse_xdg_download_dir(cfg, Path::new("/home/fede")), Some(PathBuf::from("/home/fede/Descargas")));
    }

    #[test]
    fn deduplicates_existing_filenames() {
        let dir = std::env::temp_dir().join(format!("talaria-files-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let first = unique_dest(&dir, "report.pdf");
        assert_eq!(first, dir.join("report.pdf"));
        std::fs::write(&first, b"1").unwrap();
        let second = unique_dest(&dir, "report.pdf");
        assert_eq!(second, dir.join("report (1).pdf"));
        std::fs::write(&second, b"2").unwrap();
        let third = unique_dest(&dir, "report.pdf");
        assert_eq!(third, dir.join("report (2).pdf"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
