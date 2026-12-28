//! Pure, fast, zero-regex extension and glob rule matching.

use std::collections::{BTreeMap, HashMap, HashSet};

use crate::config::IgnoreConfig;
use crate::error::CoreError;

/// Compiled, immutable rule and ignore matcher with zero regex dependencies.
#[derive(Debug, Clone)]
pub struct RuleSet {
    /// Lowercased extension -> relative destination folder.
    ext_map: HashMap<String, String>,
    /// Maximum number of dot-separated parts in any configured extension (e.g. `3` for `pkg.tar.zst`).
    max_ext_parts: usize,
    /// Lowercased active download / temp extensions (without leading dot).
    ignored_extensions: HashSet<String>,
    /// Pre-lowercased filename ignore globs (`*` and `?` wildcards).
    ignored_globs: Vec<String>,
    /// Skip dotfiles (`.gitignore`, `.env`, etc.).
    ignore_dotfiles: bool,
    /// Skip symlinks / reparse points.
    ignore_symlinks: bool,
}

/// Outcome of classifying a single filename against a [`RuleSet`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MatchOutcome<'a> {
    /// Matched a configured extension rule.
    Rule {
        /// Normalized extension key that matched (e.g. `"tar.gz"`).
        extension: String,
        /// Target folder relative to the watched root.
        destination: &'a str,
    },
    /// No configured rule matched (caller may route to `fallback_dir`).
    NoMatch,
}

impl RuleSet {
    /// Compile extension rules and ignore configuration into a compact lookup structure.
    pub fn compile(
        rules: &BTreeMap<String, String>,
        ignore: &IgnoreConfig,
    ) -> Result<Self, CoreError> {
        let mut ext_map = HashMap::with_capacity(rules.len());
        let mut max_ext_parts = 1usize;

        for (raw_ext, dest) in rules {
            let normalized = raw_ext.trim().trim_start_matches('.').to_ascii_lowercase();
            let parts = normalized.bytes().filter(|&b| b == b'.').count() + 1;
            if parts > max_ext_parts {
                max_ext_parts = parts;
            }
            ext_map.insert(normalized, dest.trim().to_string());
        }

        let ignored_extensions = ignore
            .extensions
            .iter()
            .map(|e| e.trim().trim_start_matches('.').to_ascii_lowercase())
            .filter(|e| !e.is_empty())
            .collect();

        let mut ignored_globs = Vec::with_capacity(ignore.globs.len());
        for pattern in &ignore.globs {
            if pattern.is_empty() {
                return Err(CoreError::InvalidGlob {
                    pattern: pattern.clone(),
                });
            }
            ignored_globs.push(pattern.to_ascii_lowercase());
        }

        Ok(Self {
            ext_map,
            max_ext_parts,
            ignored_extensions,
            ignored_globs,
            ignore_dotfiles: ignore.dotfiles,
            ignore_symlinks: ignore.symlinks,
        })
    }

    /// Whether dotfiles should be skipped.
    pub fn ignore_dotfiles(&self) -> bool {
        self.ignore_dotfiles
    }

    /// Whether symlinks/reparse points should be skipped.
    pub fn ignore_symlinks(&self) -> bool {
        self.ignore_symlinks
    }

    /// Return `true` if `filename` is a dotfile (starts with `.` and is not `.` / `..`).
    pub fn is_dotfile(filename: &str) -> bool {
        filename.starts_with('.') && filename != "." && filename != ".."
    }

    /// Return `true` if `filename` matches any configured ignore glob (case-insensitive `*` / `?`).
    pub fn is_ignored_glob(&self, filename: &str) -> bool {
        let mut buf = [0u8; 64];
        let lower_bytes = if filename.len() <= buf.len() && filename.is_ascii() {
            for (dst, src) in buf.iter_mut().zip(filename.bytes()) {
                *dst = src.to_ascii_lowercase();
            }
            &buf[..filename.len()]
        } else {
            return self.ignored_globs.iter().any(|pat| {
                wildcard_match(pat.as_bytes(), filename.to_ascii_lowercase().as_bytes())
            });
        };

        self.ignored_globs
            .iter()
            .any(|pat| wildcard_match(pat.as_bytes(), lower_bytes))
    }

    /// Return `true` if the final extension of `filename` is in the ignored/temp extension set.
    pub fn is_ignored_extension(&self, filename: &str) -> bool {
        let Some(ext) = single_extension(filename) else {
            return false;
        };
        let mut buf = [0u8; 32];
        if ext.len() <= buf.len() && ext.is_ascii() {
            for (dst, src) in buf.iter_mut().zip(ext.bytes()) {
                *dst = src.to_ascii_lowercase();
            }
            if let Ok(lower) = std::str::from_utf8(&buf[..ext.len()]) {
                return self.ignored_extensions.contains(lower);
            }
        }
        self.ignored_extensions.contains(&ext.to_ascii_lowercase())
    }

    /// Match `filename` against configured rules using longest compound extension first.
    ///
    /// Leading dots on dotfiles are never treated as extension separators.
    pub fn match_filename(&self, filename: &str) -> MatchOutcome<'_> {
        let searchable = filename.strip_prefix('.').unwrap_or(filename);
        let bytes = searchable.as_bytes();

        // Record up to 8 dot positions on the stack (no heap allocation for normal filenames).
        let mut stack_dots = [0usize; 8];
        let cap = self.max_ext_parts.min(stack_dots.len());
        let mut count = 0usize;

        for (idx, &b) in bytes.iter().enumerate().rev() {
            if b == b'.' && idx + 1 < bytes.len() && bytes[idx + 1] != b'.' {
                stack_dots[count] = idx;
                count += 1;
                if count >= cap {
                    break;
                }
            }
        }

        let mut lower_buf = [0u8; 32];
        for i in (0..count).rev() {
            let candidate = &searchable[stack_dots[i] + 1..];
            if candidate.is_empty() {
                continue;
            }
            if candidate.len() <= lower_buf.len() && candidate.is_ascii() {
                for (dst, src) in lower_buf.iter_mut().zip(candidate.bytes()) {
                    *dst = src.to_ascii_lowercase();
                }
                if let Ok(lower) = std::str::from_utf8(&lower_buf[..candidate.len()]) {
                    if let Some(dest) = self.ext_map.get(lower) {
                        return MatchOutcome::Rule {
                            extension: lower.to_string(),
                            destination: dest.as_str(),
                        };
                    }
                    continue;
                }
            }
            let lower = candidate.to_ascii_lowercase();
            if let Some(dest) = self.ext_map.get(&lower) {
                return MatchOutcome::Rule {
                    extension: lower,
                    destination: dest.as_str(),
                };
            }
        }

        MatchOutcome::NoMatch
    }
}

/// Iterative linear-time glob matcher supporting `*` (any sequence) and `?` (single byte).
/// Both `pattern` and `text` must already be lowercased.
fn wildcard_match(pattern: &[u8], text: &[u8]) -> bool {
    let (mut p, mut t) = (0usize, 0usize);
    let mut star_idx: Option<usize> = None;
    let mut match_idx = 0usize;

    while t < text.len() {
        if p < pattern.len() && (pattern[p] == b'?' || pattern[p] == text[t]) {
            p += 1;
            t += 1;
        } else if p < pattern.len() && pattern[p] == b'*' {
            star_idx = Some(p);
            match_idx = t;
            p += 1;
        } else if let Some(star) = star_idx {
            p = star + 1;
            match_idx += 1;
            t = match_idx;
        } else {
            return false;
        }
    }

    while p < pattern.len() && pattern[p] == b'*' {
        p += 1;
    }
    p == pattern.len()
}

/// Extract the final extension slice without allocating.
///
/// Returns `None` for extensionless files, trailing dots, and dotfiles without a second dot.
pub fn single_extension(filename: &str) -> Option<&str> {
    let searchable = filename.strip_prefix('.').unwrap_or(filename);
    let pos = searchable.rfind('.')?;
    let ext = &searchable[pos + 1..];
    if ext.is_empty() {
        None
    } else {
        Some(ext)
    }
}

/// Split a filename into `(stem, extension_with_dot)` preserving compound extensions when known.
///
/// Used by collision renaming so `archive.tar.gz` becomes `archive (1).tar.gz`
/// and `photo.jpg` becomes `photo (1).jpg`.
pub fn split_stem_and_ext<'a>(filename: &'a str, known_ext: Option<&str>) -> (&'a str, &'a str) {
    if let Some(ext) = known_ext {
        let suffix_len = ext.len() + 1; // '.' + ext
        if filename.len() > suffix_len {
            let split = filename.len() - suffix_len;
            if filename.is_char_boundary(split) && filename.as_bytes()[split] == b'.' {
                return (&filename[..split], &filename[split..]);
            }
        }
    }
    if let Some(dot) = filename.rfind('.') {
        if dot > 0 {
            return (&filename[..dot], &filename[dot..]);
        }
    }
    (filename, "")
}

/// Return `true` if `filename` uses a reserved Windows device name (`CON`, `PRN`, `AUX`, `NUL`, `COM1–9`, `LPT1–9`).
pub fn is_windows_reserved_name(filename: &str) -> bool {
    let base = filename.split('.').next().unwrap_or(filename).trim_end();
    if base.is_empty() || base.len() > 4 {
        return false;
    }
    let upper = base.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::default_rules;

    fn default_ruleset() -> RuleSet {
        RuleSet::compile(&default_rules(), &IgnoreConfig::default()).unwrap()
    }

    #[test]
    fn matches_case_insensitive_and_compound_extensions() {
        let rules = default_ruleset();
        assert_eq!(
            rules.match_filename("PHOTO.JPG"),
            MatchOutcome::Rule {
                extension: "jpg".into(),
                destination: "Images/Photos",
            }
        );
        assert_eq!(
            rules.match_filename("backup.tar.gz"),
            MatchOutcome::Rule {
                extension: "tar.gz".into(),
                destination: "Archives/TAR",
            }
        );
        assert_eq!(
            rules.match_filename("filesortify-0.2.0-1-x86_64.pkg.tar.zst"),
            MatchOutcome::Rule {
                extension: "pkg.tar.zst".into(),
                destination: "Installers",
            }
        );
        assert_eq!(
            rules.match_filename("dark-mode.user.js"),
            MatchOutcome::Rule {
                extension: "user.js".into(),
                destination: "Web",
            }
        );
        assert_eq!(rules.match_filename("README"), MatchOutcome::NoMatch);
        assert_eq!(rules.match_filename(".gitignore"), MatchOutcome::NoMatch);
    }

    #[test]
    fn ignores_partial_downloads_and_temp_globs() {
        let rules = default_ruleset();
        for name in [
            "video.mp4.crdownload",
            "ubuntu.iso.PART",
            "installer.tmp",
            "movie.aria2",
            "archive.opdownload",
            "game.!qB",
            "report.pdf.partial",
            "doc.filepart",
        ] {
            assert!(
                rules.is_ignored_extension(name),
                "expected ignored ext: {name}"
            );
        }
        assert!(rules.is_ignored_glob("~$budget.xlsx"));
        assert!(rules.is_ignored_glob("DESKTOP.INI"));
        assert!(rules.is_ignored_glob(".DS_Store"));
        assert!(rules.is_ignored_glob("file.swp"));
        assert!(!rules.is_ignored_glob("budget.xlsx"));
        assert!(!rules.is_ignored_extension("report.pdf"));
    }

    #[test]
    fn detects_windows_reserved_names() {
        for name in [
            "CON", "con.txt", "PRN.pdf", "aux.jpg", "NUL", "COM1.log", "lpt9.dat",
        ] {
            assert!(is_windows_reserved_name(name), "expected reserved: {name}");
        }
        for name in ["console.txt", "nullify.rs", "com10.txt", "notes.md"] {
            assert!(
                !is_windows_reserved_name(name),
                "unexpected reserved: {name}"
            );
        }
    }

    #[test]
    fn splits_compound_extensions_for_collision_rename() {
        assert_eq!(
            split_stem_and_ext("archive.tar.gz", Some("tar.gz")),
            ("archive", ".tar.gz")
        );
        assert_eq!(
            split_stem_and_ext("photo.JPG", Some("jpg")),
            ("photo", ".JPG")
        );
        assert_eq!(split_stem_and_ext("Makefile", None), ("Makefile", ""));
    }
}
