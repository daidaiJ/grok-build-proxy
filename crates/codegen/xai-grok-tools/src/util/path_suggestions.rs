//! Path-not-found enrichment hints for tool error messages.
//!
//! Enriches "does not exist" errors from `list_dir`, `read_file`,
//! `search_replace`, and `grep` with actionable hints.

use std::fmt;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

/// Ceiling for the single blocking-thread filesystem probe.
const HINT_TIMEOUT: Duration = Duration::from_millis(100);
/// Max similar-name suggestions
const MAX_SIMILAR: usize = 3;
/// Reduces noise from single-character names that would match on too many entries
const MIN_LEAF_LEN: usize = 2;
/// Minimum stem length for reverse substring matching (query contains entry).
/// Prevents short stems from over-matching.
const MIN_REVERSE_STEM_LEN: usize = 4;
/// Wall-clock budget for the repo-wide fallback walk. Kept under
/// [`HINT_TIMEOUT`] so the blocking probe stops itself even if the outer
/// timeout has already fired.
const REPO_WALK_BUDGET: Duration = Duration::from_millis(80);
/// Upper bound on entries visited by the repo-wide fallback walk.
const MAX_REPO_WALK_ENTRIES: usize = 25_000;

/// Enrichment hints for a path that was not found.
#[derive(Debug, Clone)]
pub struct PathNotFoundHint {
    /// A corrected path from "dropped repo folder" detection.
    pub suggestion: Option<PathBuf>,
    /// Up to [`MAX_SIMILAR`] entries from the parent directory whose names
    /// are case-insensitive substring matches of the missing leaf.
    pub similar: Vec<PathBuf>,
    /// Up to [`MAX_SIMILAR`] workspace-relative paths found by the repo-wide
    /// fuzzy fallback when the parent scan had no candidates.
    pub repo_similar: Vec<PathBuf>,
    /// Always-present CWD note for model re-orientation.
    pub cwd_note: String,
}

impl fmt::Display for PathNotFoundHint {
    /// Formats as a suffix to append after `"Error: {path} does not exist."`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(ref s) = self.suggestion {
            write!(f, " Did you mean {}?", s.display())?;
        } else if !self.similar.is_empty() {
            let names: Vec<&str> = self
                .similar
                .iter()
                .filter_map(|p| p.file_name().and_then(|n| n.to_str()))
                .collect();
            write!(
                f,
                "\nSimilar entries in parent directory: {}",
                names.join(", ")
            )?;
        } else if !self.repo_similar.is_empty() {
            let paths: Vec<String> = self
                .repo_similar
                .iter()
                .map(|p| p.display().to_string())
                .collect();
            write!(f, "\nSimilar paths in repository: {}", paths.join(", "))?;
        }

        write!(f, "\n{}", self.cwd_note)
    }
}

/// Build hints for a path-not-found error. Returns [`PathNotFoundHint`]. `path` is the resolved
/// (real) filesystem path that failed. `display_cwd` is the model-facing working directory (for the
/// CWD note).
#[tracing::instrument(name = "fs.path_not_found_hint", skip_all)]
pub async fn path_not_found_hint(path: &Path, cwd: &Path, display_cwd: &Path) -> PathNotFoundHint {
    let cwd_note = format!(
        "Note: your current working directory is {}",
        display_cwd.display()
    );

    // All filesystem probing runs in a single spawn_blocking.
    let path_owned = path.to_path_buf();
    let cwd_owned = cwd.to_path_buf();

    let result = tokio::time::timeout(
        HINT_TIMEOUT,
        tokio::task::spawn_blocking(move || collect_hints(&path_owned, &cwd_owned)),
    )
    .await;

    let (suggestion, similar, repo_similar) = match result {
        Ok(Ok(val)) => val,
        _ => (None, Vec::new(), Vec::new()),
    };

    // Remap resolved worktree path to display space so the model never
    // sees internal paths (e.g. /worktree/abc-123/...).
    let suggestion = suggestion.map(|corrected| {
        corrected
            .strip_prefix(cwd)
            .map(|rel| display_cwd.join(rel))
            .unwrap_or_else(|_| {
                tracing::warn!(
                    corrected = %corrected.display(),
                    cwd = %cwd.display(),
                    "corrected path not under cwd; falling back to corrected path"
                );
                corrected
            })
    });

    PathNotFoundHint {
        suggestion,
        similar,
        repo_similar,
        cwd_note,
    }
}

/// Format a path-not-found error message. When `hints_enabled` is `false`, returns a bare error string. When `true`, appends CWD note, "did you
/// mean?" correction, or similar-name suggestions via [`path_not_found_hint`]. `display_path` is the model-facing path (for the error message).
/// `resolved_path` is the real filesystem path (for hint lookups).
pub async fn format_not_found_error(
    display_path: &Path,
    resolved_path: &Path,
    cwd: &Path,
    display_cwd: &Path,
    hints_enabled: bool,
) -> String {
    let base = format!("Error: {} does not exist.", display_path.display());
    if !hints_enabled {
        return base;
    }
    let hint = path_not_found_hint(resolved_path, cwd, display_cwd).await;
    format!("{base}{hint}")
}

/// Returns `(suggestion, similar, repo_similar)` where `suggestion` is a
/// corrected path from "dropped repo folder" detection (raw, not yet remapped
/// to display space), `similar` is a list of substring-matched sibling entries,
/// and `repo_similar` is a repo-wide fuzzy fallback used only when the parent
/// directory had no candidates.
fn collect_hints(path: &Path, cwd: &Path) -> (Option<PathBuf>, Vec<PathBuf>, Vec<PathBuf>) {
    if let Some(corrected) = try_suggest_under_cwd(path, cwd) {
        return (Some(corrected), Vec::new(), Vec::new());
    }
    let similar = find_similar_entries(path);
    if !similar.is_empty() {
        return (None, similar, Vec::new());
    }
    let repo_similar = find_repo_similar_entries(path, cwd);
    (None, similar, repo_similar)
}

/// Detect the "dropped repo folder" pattern. If the model asks for `/parent/foo` but cwd is
/// `/parent/repo`, check whether `/parent/repo/foo` exists. Only fires when the requested path is
/// under cwd's parent but not already under cwd.
fn try_suggest_under_cwd(path: &Path, cwd: &Path) -> Option<PathBuf> {
    if !path.is_absolute() || path.starts_with(cwd) {
        return None;
    }

    let cwd_parent = cwd.parent()?;
    let rel_from_parent = path.strip_prefix(cwd_parent).ok()?;

    // Guard against existing paths outside of repo.
    if let Some(std::path::Component::Normal(first)) = rel_from_parent.components().next() {
        let sibling = cwd_parent.join(first);
        if sibling != cwd && sibling.exists() {
            return None;
        }
    }

    let candidate = cwd.join(rel_from_parent);
    candidate.exists().then_some(candidate)
}

/// Scan the parent directory for entries whose names are case-insensitive
/// substring matches of the missing leaf name.
fn find_similar_entries(path: &Path) -> Vec<PathBuf> {
    let parent = match path.parent() {
        Some(p) => p,
        None => return Vec::new(),
    };
    let base = match path.file_name().and_then(|n| n.to_str()) {
        Some(b) if b.len() >= MIN_LEAF_LEN => b.to_lowercase(),
        _ => return Vec::new(),
    };

    // Strip extension from the query leaf for stem-level comparison.
    let base_stem = Path::new(&base)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(&base)
        .to_lowercase();

    let read_dir = match std::fs::read_dir(parent) {
        Ok(rd) => rd,
        Err(_) => return Vec::new(),
    };

    let mut matches = Vec::new();
    for entry in read_dir.flatten() {
        let name = entry.file_name().to_string_lossy().to_lowercase();
        if name == base {
            continue;
        }

        let name_stem = Path::new(&name)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(&name)
            .to_lowercase();

        // Find file matches that are substrings or reverse substrings up to MIN_REVERSE_STEM_LEN
        let forward = name_stem.contains(&base_stem);
        let reverse =
            !forward && name_stem.len() >= MIN_REVERSE_STEM_LEN && base_stem.contains(&name_stem);
        if forward || reverse {
            matches.push(entry.path());
            if matches.len() >= MAX_SIMILAR {
                break;
            }
        }
    }
    matches
}

/// Bounded, ignore-aware repo-wide fallback: score workspace entries by leaf
/// similarity and shared parent-path components, returning up to
/// [`MAX_SIMILAR`] relative paths.
fn find_repo_similar_entries(path: &Path, cwd: &Path) -> Vec<PathBuf> {
    let query_rel = if let Ok(rel) = path.strip_prefix(cwd) {
        rel.to_path_buf()
    } else if !path.has_root() {
        path.to_path_buf()
    } else {
        // Absolute/rooted paths outside the workspace keep the old "no
        // suggestion" behavior; dropped-folder detection already handled
        // common remaps.
        return Vec::new();
    };
    let Some(query_leaf_raw) = query_rel.file_name().and_then(|name| name.to_str()) else {
        return Vec::new();
    };
    if query_leaf_raw.chars().count() < MIN_LEAF_LEN {
        return Vec::new();
    }
    let query_leaf = query_leaf_raw.to_lowercase();
    let query_components = path_components_lower(&query_rel);
    let query_parent = query_components
        .get(..query_components.len().saturating_sub(1))
        .unwrap_or(&[]);

    let mut builder = ignore::WalkBuilder::new(cwd);
    builder
        .standard_filters(true)
        .require_git(false)
        .follow_links(false);

    let deadline = Instant::now() + REPO_WALK_BUDGET;
    let mut candidates: Vec<(i64, PathBuf)> = Vec::new();
    let mut scanned = 0usize;
    for entry in builder.build() {
        if scanned >= MAX_REPO_WALK_ENTRIES || Instant::now() >= deadline {
            break;
        }
        scanned += 1;
        let Ok(entry) = entry else { continue };
        if entry.depth() == 0 {
            continue;
        }
        let Ok(rel) = entry.path().strip_prefix(cwd) else {
            continue;
        };
        let candidate_leaf = entry.file_name().to_string_lossy().to_lowercase();
        let Some(leaf_score) = leaf_match_score(&query_leaf, &candidate_leaf) else {
            continue;
        };
        let candidate_components = path_components_lower(rel);
        let candidate_parent = candidate_components
            .get(..candidate_components.len().saturating_sub(1))
            .unwrap_or(&[]);
        let score = leaf_score + parent_context_score(query_parent, candidate_parent);
        candidates.push((score, rel.to_path_buf()));
    }

    candidates
        .sort_unstable_by(|left, right| right.0.cmp(&left.0).then_with(|| left.1.cmp(&right.1)));
    candidates.truncate(MAX_SIMILAR);
    candidates.into_iter().map(|(_, path)| path).collect()
}

fn path_components_lower(path: &Path) -> Vec<String> {
    path.components()
        .filter_map(|component| match component {
            Component::Normal(part) => Some(part.to_string_lossy().to_lowercase()),
            _ => None,
        })
        .collect()
}

fn leaf_match_score(query: &str, candidate: &str) -> Option<i64> {
    if query == candidate {
        return Some(1000);
    }
    let query_path = Path::new(query);
    let candidate_path = Path::new(candidate);
    let query_stem = query_path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or(query);
    let candidate_stem = candidate_path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or(candidate);
    let query_ext = query_path.extension().and_then(|ext| ext.to_str());
    let candidate_ext = candidate_path.extension().and_then(|ext| ext.to_str());
    if query_stem == candidate_stem
        && query_stem.chars().count() >= MIN_LEAF_LEN
        && (query_ext.is_none() || candidate_ext.is_none())
    {
        return Some(900);
    }
    let query_len = query.chars().count();
    let candidate_len = candidate.chars().count();
    if query_len >= MIN_LEAF_LEN && candidate.contains(query) {
        return Some(650 + (query_len * 100 / candidate_len.max(1)) as i64);
    }
    if candidate_len >= MIN_REVERSE_STEM_LEN && query.contains(candidate) {
        return Some(650 + (candidate_len * 100 / query_len.max(1)) as i64);
    }
    let distance = levenshtein_distance(query, candidate);
    let max_len = query_len.max(candidate_len);
    let threshold = match max_len {
        0..=4 => 1,
        5..=10 => 2,
        11..=16 => 3,
        _ => 4,
    };
    if distance <= threshold {
        return Some(800 - (distance as i64) * 60);
    }
    let query_stem_len = query_stem.chars().count();
    let candidate_stem_len = candidate_stem.chars().count();
    if query_stem != candidate_stem
        && query_stem_len >= MIN_REVERSE_STEM_LEN
        && candidate_stem.contains(query_stem)
    {
        return Some(520 + (query_stem_len * 100 / candidate_stem_len.max(1)) as i64);
    }
    if query_stem != candidate_stem
        && candidate_stem_len >= MIN_REVERSE_STEM_LEN
        && query_stem.contains(candidate_stem)
    {
        return Some(520 + (candidate_stem_len * 100 / query_stem_len.max(1)) as i64);
    }
    None
}

fn parent_context_score(query_parent: &[String], candidate_parent: &[String]) -> i64 {
    let lcs = lcs_component_count(query_parent, candidate_parent) as i64;
    let prefix = query_parent
        .iter()
        .zip(candidate_parent)
        .take_while(|(left, right)| left == right)
        .count() as i64;
    let suffix = query_parent
        .iter()
        .rev()
        .zip(candidate_parent.iter().rev())
        .take_while(|(left, right)| left == right)
        .count() as i64;
    let depth_delta = query_parent.len().abs_diff(candidate_parent.len()) as i64;
    (lcs * 100 + prefix * 20 + suffix * 20 - depth_delta * 50).max(0)
}

fn lcs_component_count(left: &[String], right: &[String]) -> usize {
    let mut previous = vec![0usize; right.len() + 1];
    let mut current = vec![0usize; right.len() + 1];
    for left_item in left {
        for (index, right_item) in right.iter().enumerate() {
            current[index + 1] = if left_item == right_item {
                previous[index] + 1
            } else {
                current[index].max(previous[index + 1])
            };
        }
        std::mem::swap(&mut previous, &mut current);
    }
    previous[right.len()]
}

fn levenshtein_distance(left: &str, right: &str) -> usize {
    let left: Vec<char> = left.chars().collect();
    let right: Vec<char> = right.chars().collect();
    let mut previous: Vec<usize> = (0..=right.len()).collect();
    let mut current = vec![0usize; right.len() + 1];
    for (left_index, left_char) in left.iter().enumerate() {
        current[0] = left_index + 1;
        for (right_index, right_char) in right.iter().enumerate() {
            let cost = usize::from(left_char != right_char);
            current[right_index + 1] = (previous[right_index + 1] + 1)
                .min(current[right_index] + 1)
                .min(previous[right_index] + cost);
        }
        std::mem::swap(&mut previous, &mut current);
    }
    previous[right.len()]
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    // Unit tests here cover internal invariants (guards, caps, priority,
    // Display formatting). Broader integration fixtures live in
    // tests/path_suggestions_production.rs.

    // ── CWD note ──────────────────────────────────────────────────────

    #[tokio::test]
    async fn cwd_note_always_present() {
        let tmp = TempDir::new().unwrap();
        let cwd = tmp.path();
        let missing = cwd.join("nonexistent");

        let hint = path_not_found_hint(&missing, cwd, cwd).await;

        assert!(hint.cwd_note.contains(&cwd.display().to_string()));
        assert!(hint.suggestion.is_none());
        assert!(hint.similar.is_empty());
    }

    // ── "dropped repo folder" detection ───────────────────────────────

    #[tokio::test]
    async fn dropped_repo_folder_detected() {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        let target = repo.join("src");
        std::fs::create_dir_all(&target).unwrap();

        let bad_path = tmp.path().join("src");
        let hint = path_not_found_hint(&bad_path, &repo, &repo).await;

        assert_eq!(hint.suggestion.as_deref(), Some(target.as_path()));
    }

    #[tokio::test]
    async fn dropped_repo_folder_not_triggered_for_path_under_cwd() {
        let tmp = TempDir::new().unwrap();
        let cwd = tmp.path().to_path_buf();
        let path = cwd.join("some_missing_file.rs");

        let hint = path_not_found_hint(&path, &cwd, &cwd).await;

        assert!(hint.suggestion.is_none());
    }

    #[tokio::test]
    async fn dropped_repo_folder_not_triggered_for_existing_sibling() {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        let repo_backup = tmp.path().join("repo_backup");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&repo_backup).unwrap();
        std::fs::create_dir_all(repo.join("repo_backup")).unwrap();
        std::fs::write(repo.join("repo_backup/config"), b"").unwrap();

        let bad_path = repo_backup.join("config");
        let hint = path_not_found_hint(&bad_path, &repo, &repo).await;

        assert!(
            hint.suggestion.is_none(),
            "should not suggest path under cwd when model targets an existing sibling"
        );
    }

    #[tokio::test]
    async fn suggestion_takes_priority_over_similar_scan() {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::create_dir(tmp.path().join("src_old")).unwrap();

        let bad_path = tmp.path().join("src");
        let hint = path_not_found_hint(&bad_path, &repo, &repo).await;

        assert!(hint.suggestion.is_some());
        assert!(hint.similar.is_empty());
    }

    // ── similar-name scan (internal invariants) ───────────────────────

    #[tokio::test]
    async fn similar_name_multi_match() {
        let tmp = TempDir::new().unwrap();
        std::fs::write(tmp.path().join("helpers.rs"), b"").unwrap();
        std::fs::write(tmp.path().join("helper_test.rs"), b"").unwrap();

        let missing = tmp.path().join("helper");
        let hint = path_not_found_hint(&missing, tmp.path(), tmp.path()).await;

        let names: Vec<String> = hint
            .similar
            .iter()
            .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
            .collect();
        assert!(names.contains(&"helpers.rs".to_string()), "got: {names:?}");
        assert!(
            names.contains(&"helper_test.rs".to_string()),
            "got: {names:?}"
        );
    }

    #[tokio::test]
    async fn similar_name_cap_at_max() {
        let tmp = TempDir::new().unwrap();
        for i in 0..10 {
            std::fs::write(tmp.path().join(format!("test_{i}.rs")), b"").unwrap();
        }

        let missing = tmp.path().join("test");
        let hint = path_not_found_hint(&missing, tmp.path(), tmp.path()).await;

        assert_eq!(hint.similar.len(), MAX_SIMILAR);
    }

    #[tokio::test]
    async fn similar_name_short_entry_not_matched() {
        let tmp = TempDir::new().unwrap();
        std::fs::write(tmp.path().join("he"), b"").unwrap();
        std::fs::write(tmp.path().join("rs"), b"").unwrap();

        let missing = tmp.path().join("helpers_test");
        let hint = path_not_found_hint(&missing, tmp.path(), tmp.path()).await;

        assert!(
            hint.similar.is_empty(),
            "short entries should not match: got {:?}",
            hint.similar
        );
    }

    // ── Display formatting ────────────────────────────────────────────

    #[test]
    fn display_with_suggestion() {
        let hint = PathNotFoundHint {
            suggestion: Some(PathBuf::from("/project/repo/src")),
            similar: Vec::new(),
            repo_similar: Vec::new(),
            cwd_note: "Note: your current working directory is /project/repo".into(),
        };
        let output = hint.to_string();
        assert!(output.contains("Did you mean /project/repo/src?"));
        assert!(output.contains("Note: your current working directory is"));
    }

    #[test]
    fn display_with_similar() {
        let hint = PathNotFoundHint {
            suggestion: None,
            similar: vec![
                PathBuf::from("/project/helpers.rs"),
                PathBuf::from("/project/helper_test.rs"),
            ],
            repo_similar: Vec::new(),
            cwd_note: "Note: your current working directory is /project".into(),
        };
        let output = hint.to_string();
        assert!(output.contains("Similar entries in parent directory:"));
        assert!(output.contains("helpers.rs"));
        assert!(output.contains("helper_test.rs"));
    }

    #[test]
    fn display_empty() {
        let hint = PathNotFoundHint {
            suggestion: None,
            similar: Vec::new(),
            repo_similar: Vec::new(),
            cwd_note: "Note: your current working directory is /project".into(),
        };
        let output = hint.to_string();
        assert!(!output.contains("Did you mean"));
        assert!(!output.contains("Similar entries"));
        assert!(output.contains("Note: your current working directory is /project"));
    }

    #[test]
    fn display_with_repo_similar() {
        let hint = PathNotFoundHint {
            suggestion: None,
            similar: Vec::new(),
            repo_similar: vec![
                PathBuf::from("crates/app/src/right/mod.rs"),
                PathBuf::from("crates/app/src/util/helper.rs"),
            ],
            cwd_note: "Note: your current working directory is /project".into(),
        };
        let output = hint.to_string();
        assert!(output.contains("Similar paths in repository:"));
        assert!(output.contains("crates/app/src/right/mod.rs"));
        assert!(output.contains("crates/app/src/util/helper.rs"));
    }

    #[test]
    fn leaf_match_scoring_prefers_closer_names() {
        assert_eq!(leaf_match_score("mod.rs", "mod.rs"), Some(1000));
        assert!(leaf_match_score("modd.rs", "mod.rs").is_some());
        assert!(leaf_match_score("helper", "helpers.rs").is_some());
        assert!(leaf_match_score("billingfeaturesimpl.kt", "billingfeatures.kt").is_some());
        assert!(leaf_match_score("src", "scripts").is_none());
        assert!(leaf_match_score("cargo.toml", "cargo.lock").is_none());
        assert!(leaf_match_score("helpers_test", "he").is_none());
        assert!(leaf_match_score("xyz_nonexistent", "totally_unrelated.py").is_none());
    }

    #[test]
    fn parent_context_score_prefers_matching_components() {
        let query = ["crates", "app", "src", "wrong"];
        let near = ["crates", "app", "src", "right"];
        let far = ["crates", "other", "src", "right"];
        let near: Vec<String> = near.iter().map(|part| part.to_string()).collect();
        let far: Vec<String> = far.iter().map(|part| part.to_string()).collect();
        let query: Vec<String> = query.iter().map(|part| part.to_string()).collect();
        assert!(parent_context_score(&query, &near) > parent_context_score(&query, &far));
    }
}
