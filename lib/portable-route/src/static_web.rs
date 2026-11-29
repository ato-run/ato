//! Path and media-type vocabulary shared by the portable tree validator and
//! the Static Web materializer that produces the same tree.
//!
//! The error text is part of profile refusals, so it keeps the wording the
//! Static Web manifest has always printed for the same rule.

use std::path::Path;

use unicode_normalization::UnicodeNormalization;

/// A rejected portable tree entry path. The rule is the Static Web manifest's
/// own: a relative, normalized, traversal-free path with no empty segment.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("static web manifest path is invalid: {0}")]
pub struct InvalidRelativePath(pub String);

/// The one media-type table. Exported so the Formation Static lane can ask the
/// same question the producer will ask, rather than keeping a second copy of
/// the extension list that could answer differently.
pub fn media_type_for(path: &str) -> Option<&'static str> {
    let extension = Path::new(path).extension()?.to_str()?;
    match extension {
        // ── live-artifact compatibility, not new format support ──────────
        //
        // These three were dropped from this table at some point while the
        // legacy Builder daemon kept emitting them, and staging is serving
        // artifacts that contain all three today. B1-S measured the gap on
        // `gabrielecirulli/2048@478b6ec`: the live manifest names
        // `image/x-icon`, `font/woff` and `application/vnd.ms-fontobject`,
        // and this table could type none of them — so re-forming that source
        // lost a favicon and two of the three Clear Sans font sources, and
        // still reported success.
        //
        // Deliberately only these three. The table stays an explicit,
        // deterministic list: no OS MIME database, no content sniffing, and
        // nothing added because it "seemed useful too". `woff2` was already
        // here; `woff` and `eot` are its older siblings that real pages still
        // reference from the same `@font-face` block.
        "ico" => Some("image/x-icon"),
        "woff" => Some("font/woff"),
        "eot" => Some("application/vnd.ms-fontobject"),
        "js" | "mjs" => Some("application/javascript; charset=utf-8"),
        "json" => Some("application/json; charset=utf-8"),
        "wasm" => Some("application/wasm"),
        "bin" => Some("application/octet-stream"),
        "woff2" => Some("font/woff2"),
        "avif" => Some("image/avif"),
        "gif" => Some("image/gif"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "png" => Some("image/png"),
        "svg" => Some("image/svg+xml"),
        "webp" => Some("image/webp"),
        "css" => Some("text/css; charset=utf-8"),
        "html" | "htm" => Some("text/html; charset=utf-8"),
        "txt" => Some("text/plain; charset=utf-8"),
        _ => None,
    }
}

pub fn validate_relative_path(path: &str) -> Result<(), InvalidRelativePath> {
    if path.is_empty()
        || path.starts_with('/')
        || path.contains('\\')
        || path.contains('\0')
        || path != path.nfc().collect::<String>()
        || path
            .split('/')
            .any(|segment| segment.is_empty() || segment == "." || segment == "..")
    {
        return Err(InvalidRelativePath(path.to_owned()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The compatibility fix added exactly three extensions and nothing else.
    /// A table that grows by "while we are here" stops being a contract.
    #[test]
    fn media_type_table_was_widened_by_exactly_three_extensions() {
        assert_eq!(media_type_for("a.ico"), Some("image/x-icon"));
        assert_eq!(media_type_for("a.woff"), Some("font/woff"));
        assert_eq!(
            media_type_for("a.eot"),
            Some("application/vnd.ms-fontobject")
        );
        // Neighbours a MIME database would have brought along, still refused.
        for path in [
            "a.ttf",
            "a.otf",
            "a.md",
            "a.scss",
            "a.map",
            "a.xml",
            "a.pdf",
            "a.mp4",
            "a.ico.bak",
            "Rakefile",
            ".gitignore",
        ] {
            assert_eq!(media_type_for(path), None, "{path} must not be typed");
        }
    }

    #[test]
    fn rejects_unsafe_or_non_normalized_paths() {
        for path in [
            "",
            "/index.html",
            "assets\\app.js",
            "assets/../app.js",
            "assets//app.js",
            "./index.html",
            "cafe\u{301}.txt",
            "nul\0.txt",
        ] {
            assert!(validate_relative_path(path).is_err(), "{path:?}");
        }
    }
}
