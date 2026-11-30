//! Unified diffs for tools that change files. The engine snapshots watched files
//! before executing a tool and sends the diff with `ToolFinished`, so the transcript
//! shows what actually changed instead of only a byte count.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::tools::{ToolContext, arg_str, safe_path};

/// Maximum number of diff lines kept for display.
const MAX_LINES: usize = 400;
/// Context lines around each change group.
const CONTEXT: usize = 2;

#[derive(Clone, Debug)]
pub struct Watched {
    pub path: PathBuf,
    pub label: String,
    /// File contents before the tool ran; `None` means the file did not exist.
    pub before: Option<String>,
}

/// Resolve and snapshot every file a tool is about to touch. Directory targets
/// (recursive delete, move or copy) are expanded into their text descendants, since
/// a directory itself cannot be read as text.
pub fn watch(ctx: &ToolContext, name: &str, args: &Value) -> Vec<Watched> {
    let mut out = Vec::new();
    for (path, base_label) in watched_paths(ctx, name, args) {
        if path.is_dir() {
            let mut files = Vec::new();
            crate::tools::collect_files(&path, &mut files, 0);
            files.sort();
            for file in files {
                let sub_label = label(ctx, &file);
                out.push(Watched { before: fs::read_to_string(&file).ok(), path: file, label: sub_label });
            }
        } else {
            out.push(Watched { before: fs::read_to_string(&path).ok(), path, label: base_label });
        }
    }
    out
}

fn watched_paths(ctx: &ToolContext, name: &str, args: &Value) -> Vec<(PathBuf, String)> {
    let mut out = Vec::new();
    let mut push = |raw: &str| {
        if let Ok(p) = safe_path(ctx, raw) {
            let label = label(ctx, &p);
            out.push((p, label));
        }
    };
    match name {
        "write_file" | "edit_file" | "multi_edit" | "append_file" | "delete_file" => {
            if let Ok(raw) = arg_str(args, "path") { push(&raw); }
        }
        "move_file" | "copy_file" => {
            for key in ["from", "to"] {
                if let Ok(raw) = arg_str(args, key) { push(&raw); }
            }
        }
        "apply_patch" => {
            if let Ok(patch) = arg_str(args, "patch") {
                for line in patch.lines() {
                    let line = line.trim();
                    let raw = line.strip_prefix("*** Add File:")
                        .or_else(|| line.strip_prefix("*** Update File:"))
                        .or_else(|| line.strip_prefix("*** Delete File:"));
                    if let Some(raw) = raw { push(raw.trim()); }
                }
            }
        }
        _ => {}
    }
    out
}

fn label(ctx: &ToolContext, path: &Path) -> String {
    let root = ctx.workspace.canonicalize().unwrap_or_else(|_| ctx.workspace.clone());
    path.strip_prefix(&root)
        .or_else(|_| path.strip_prefix(&ctx.workspace))
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

/// Build a unified diff from snapshots taken before the tool ran. Returns `None`
/// when no watched file changed.
pub fn build(watched: &[Watched]) -> Option<String> {
    let mut out = String::new();
    let mut lines = 0usize;
    for w in watched {
        let after = fs::read_to_string(&w.path).ok();
        if after == w.before { continue; }
        let a: Vec<String> = w.before.iter().flat_map(|s| s.lines().map(str::to_owned)).collect();
        let b: Vec<String> = after.iter().flat_map(|s| s.lines().map(str::to_owned)).collect();
        // A trailing-newline change or a new empty file leaves the line lists equal.
        // Report it explicitly instead of publishing "files are identical".
        let chunk = if a == b {
            newline_diff(&w.label, w.before.as_deref(), after.as_deref())
        } else {
            unified_diff(&a, &b, &format!("a/{}", w.label), &format!("b/{}", w.label))
        };
        let chunk_lines = chunk.lines().count();
        if lines + chunk_lines > MAX_LINES {
            let room = MAX_LINES.saturating_sub(lines);
            let kept: String = chunk.lines().take(room).collect::<Vec<_>>().join("\n");
            out.push_str(&kept);
            out.push_str("\n… [diff truncated]\n");
            break;
        }
        out.push_str(&chunk);
        lines += chunk_lines;
    }
    if out.is_empty() { None } else { Some(out) }
}

/// Diff for a change that line-based comparison sees as identical (trailing newline
/// or file creation/emptying), so the UI never shows the "files are identical" marker
/// for a real edit.
fn newline_diff(label: &str, before: Option<&str>, after: Option<&str>) -> String {
    let mut out = format!("--- a/{label}\n+++ b/{label}\n");
    if before.is_none() {
        out.push_str("@@ -0,0 +0,0 @@\n(created empty file)\n");
    } else if after.is_none() || after == Some("") {
        out.push_str("@@ -1,0 +0,0 @@\n(file emptied)\n");
    } else {
        let text = after.unwrap_or("");
        let last = text.lines().last().unwrap_or("");
        out.push_str(&format!("@@ -1 +1 @@\n {last}\n"));
        if !before.unwrap_or("").ends_with('\n') {
            out.push_str("\\ No newline at end of file\n");
        }
        if !text.ends_with('\n') {
            out.push_str("\\ No newline at end of file\n");
        }
    }
    out
}

/// Unified diff of two line lists, with `CONTEXT` lines around each change group.
pub fn unified_diff(a: &[String], b: &[String], name_a: &str, name_b: &str) -> String {
    let ops = if a.len().saturating_mul(b.len()) <= 100_000 { lcs_diff(a, b) } else { naive_diff(a, b) };
    let changed: Vec<usize> = ops.iter().enumerate().filter(|(_, (c, _))| *c != ' ').map(|(i, _)| i).collect();
    if changed.is_empty() { return "(files are identical)".into(); }
    let mut out = format!("--- {name_a}\n+++ {name_b}\n");
    let mut groups: Vec<(usize, usize)> = Vec::new();
    for &idx in &changed {
        if let Some(last) = groups.last_mut() {
            if idx <= last.1 + CONTEXT * 2 { last.1 = idx; continue; }
        }
        groups.push((idx, idx));
    }
    // Carry the prefix counts forward instead of rescanning ops[..start] per group.
    let mut old_prefix = 0usize;
    let mut new_prefix = 0usize;
    let mut cursor = 0usize;
    for (first, last) in groups {
        let start = first.saturating_sub(CONTEXT).max(cursor);
        let end = (last + CONTEXT + 1).min(ops.len());
        old_prefix += ops[cursor..start].iter().filter(|(c, _)| *c != '+').count();
        new_prefix += ops[cursor..start].iter().filter(|(c, _)| *c != '-').count();
        let old_count = ops[start..end].iter().filter(|(c, _)| *c != '+').count();
        let new_count = ops[start..end].iter().filter(|(c, _)| *c != '-').count();
        out.push_str(&format!("@@ -{},{} +{},{} @@\n", old_prefix + 1, old_count, new_prefix + 1, new_count));
        for (c, text) in &ops[start..end] { out.push_str(&format!("{c}{text}\n")); }
        old_prefix += old_count;
        new_prefix += new_count;
        cursor = end;
    }
    out
}

fn lcs_diff(a: &[String], b: &[String]) -> Vec<(char, String)> {
    let (n, m) = (a.len(), b.len());
    let mut dp = vec![vec![0usize; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            dp[i][j] = if a[i] == b[j] { dp[i + 1][j + 1] + 1 } else { dp[i + 1][j].max(dp[i][j + 1]) };
        }
    }
    let (mut i, mut j) = (0usize, 0usize);
    let mut ops = Vec::new();
    while i < n && j < m {
        if a[i] == b[j] { ops.push((' ', a[i].clone())); i += 1; j += 1; }
        else if dp[i + 1][j] >= dp[i][j + 1] { ops.push(('-', a[i].clone())); i += 1; }
        else { ops.push(('+', b[j].clone())); j += 1; }
    }
    while i < n { ops.push(('-', a[i].clone())); i += 1; }
    while j < m { ops.push(('+', b[j].clone())); j += 1; }
    ops
}

fn naive_diff(a: &[String], b: &[String]) -> Vec<(char, String)> {
    let mut ops = Vec::new();
    let shared = a.len().min(b.len());
    for i in 0..shared {
        if a[i] == b[i] { ops.push((' ', a[i].clone())); }
        else { ops.push(('-', a[i].clone())); ops.push(('+', b[i].clone())); }
    }
    for i in shared..a.len() { ops.push(('-', a[i].clone())); }
    for j in shared..b.len() { ops.push(('+', b[j].clone())); }
    ops
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(s: &str) -> Vec<String> { s.lines().map(str::to_owned).collect() }

    #[test]
    fn diff_shows_added_and_removed_lines() {
        let d = unified_diff(&lines("one\ntwo\nthree\n"), &lines("one\nTWO\nthree\nfour\n"), "a/f", "b/f");
        assert!(d.starts_with("--- a/f\n+++ b/f\n"));
        assert!(d.contains("-two\n+TWO\n"));
        assert!(d.contains("+four\n"));
        assert!(d.contains(" one\n"));
    }

    #[test]
    fn new_file_is_all_additions() {
        let d = unified_diff(&[], &lines("# Rivo\n\nA native agent.\n"), "a/f", "b/f");
        assert!(d.contains("@@ -1,0 +1,3 @@"));
        let adds = d.lines().filter(|l| l.starts_with('+') && !l.starts_with("+++")).count();
        assert_eq!(adds, 3);
    }

    #[test]
    fn identical_files_have_no_diff() {
        assert_eq!(unified_diff(&lines("a\nb\n"), &lines("a\nb\n"), "a/f", "b/f"), "(files are identical)");
    }

    #[test]
    fn trailing_newline_change_is_reported() {
        let d = newline_diff("f", Some("x"), Some("x\n"));
        assert!(d.contains("--- a/f\n+++ b/f\n"), "{d}");
        assert!(d.contains("\\ No newline at end of file"), "{d}");
        assert!(!d.contains("files are identical"), "{d}");
    }

    #[test]
    fn created_empty_file_gets_a_diff() {
        let d = newline_diff("f", None, Some(""));
        assert!(d.contains("(created empty file)"), "{d}");
    }

    #[test]
    fn separated_changes_produce_multiple_hunks() {
        let old = lines("a\nb\nc\nd\ne\nf\ng\nh\ni\nj\n");
        let new = lines("A\nb\nc\nd\ne\nf\ng\nh\ni\nJ\n");
        let d = unified_diff(&old, &new, "a/f", "b/f");
        assert_eq!(d.lines().filter(|l| l.starts_with("@@")).count(), 2, "{d}");
        assert!(d.contains("-a\n") && d.contains("-j\n"), "{d}");
    }

    #[test]
    fn directory_targets_are_expanded_into_file_snapshots() {
        use crate::tools::ToolContext;
        use serde_json::json;
        let dir = std::env::temp_dir().join(format!("rivo-diff-dir-test-{}", std::process::id()));
        let sub = dir.join("nested");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join("a.txt"), "hello\n").unwrap();
        let ctx = ToolContext::new(dir.clone(), crate::settings::AgentMode::Agent, Vec::new());
        let watched = watch(&ctx, "delete_file", &json!({"path":"nested","recursive":true}));
        assert_eq!(watched.len(), 1, "{watched:?}");
        assert_eq!(watched[0].before.as_deref(), Some("hello\n"));
        std::fs::remove_dir_all(&dir).ok();
    }
}
