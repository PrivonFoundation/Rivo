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
    /// A directory target: re-scan it after the tool to find newly added files.
    pub is_dir: bool,
    /// Descendants omitted by the size/depth limits.
    pub skipped: usize,
}

impl Watched {
    pub fn file(path: PathBuf, label: String, before: Option<String>) -> Self {
        Self { path, label, before, is_dir: false, skipped: 0 }
    }

    fn dir(path: PathBuf, label: String, skipped: usize) -> Self {
        Self { path, label, before: None, is_dir: true, skipped }
    }
}

/// Maximum depth when expanding a directory target.
const MAX_DEPTH: usize = 32;
/// Files larger than this are skipped; diffs are for text editing, not binaries.
const MAX_FILE_BYTES: u64 = 1024 * 1024;

/// Collect regular files below `dir`. Unlike `tools::collect_files`, this includes
/// hidden names and deep paths, and it never follows symlinks: a symlink inside a
/// deleted directory must not leak the contents of a file outside the workspace.
fn collect_confined(dir: &Path, out: &mut Vec<PathBuf>, depth: usize, skipped: &mut usize) {
    if depth > MAX_DEPTH { *skipped += 1; return; }
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else { continue };
        if meta.file_type().is_symlink() { continue; }
        if meta.is_dir() {
            collect_confined(&path, out, depth + 1, skipped);
        } else if meta.is_file() {
            if meta.len() > MAX_FILE_BYTES { *skipped += 1; } else { out.push(path); }
        }
    }
}

fn descendant_label(base: &str, dir: &Path, file: &Path) -> String {
    let rel = file.strip_prefix(dir).unwrap_or(file).to_string_lossy().replace('\\', "/");
    format!("{base}/{rel}")
}

/// Resolve and snapshot every file a tool is about to touch. Directory targets
/// (recursive delete, move or copy) are expanded into their text descendants, since
/// a directory itself cannot be read as text.
pub fn watch(ctx: &ToolContext, name: &str, args: &Value) -> Vec<Watched> {
    let mut out = Vec::new();
    for (path, base_label) in watched_paths(ctx, name, args) {
        if path.is_dir() {
            let mut files = Vec::new();
            let mut skipped = 0;
            collect_confined(&path, &mut files, 0, &mut skipped);
            files.sort();
            for file in files {
                let sub_label = descendant_label(&base_label, &path, &file);
                let before = fs::read_to_string(&file).ok();
                out.push(Watched::file(file, sub_label, before));
            }
            // Keep the directory itself so build can find files added later.
            out.push(Watched::dir(path, base_label, skipped));
        } else {
            let before = fs::read_to_string(&path).ok();
            out.push(Watched::file(path, base_label, before));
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
fn append_chunk(out: &mut String, lines: &mut usize, chunk: &str) -> bool {
    if chunk.is_empty() { return true; }
    let count = chunk.lines().count();
    if *lines + count > MAX_LINES {
        let room = MAX_LINES.saturating_sub(*lines);
        let kept: String = chunk.lines().take(room).collect::<Vec<_>>().join("\n");
        out.push_str(&kept);
        out.push_str("\n… [diff truncated]\n");
        *lines = MAX_LINES;
        return false;
    }
    out.push_str(chunk);
    *lines += count;
    true
}

pub fn build(watched: &[Watched]) -> Option<String> {
    let mut out = String::new();
    let mut lines = 0usize;
    for w in watched {
        let mut changes: Vec<(String, Option<String>, Option<String>)> = Vec::new();
        let mut skipped = w.skipped;
        if w.is_dir {
            // Re-scan after the tool so files added by a copy/move are shown too.
            let mut files = Vec::new();
            collect_confined(&w.path, &mut files, 0, &mut skipped);
            files.sort();
            for file in files {
                // Files that already existed are watched individually.
                if watched.iter().any(|other| other.path == file) { continue; }
                let sub_label = descendant_label(&w.label, &w.path, &file);
                changes.push((sub_label, None, fs::read_to_string(&file).ok()));
            }
        } else {
            changes.push((w.label.clone(), w.before.clone(), fs::read_to_string(&w.path).ok()));
        }
        for (label, before, after) in changes {
            if after == before { continue; }
            let a: Vec<String> = before.iter().flat_map(|s| s.lines().map(str::to_owned)).collect();
            let b: Vec<String> = after.iter().flat_map(|s| s.lines().map(str::to_owned)).collect();
            // Equal line lists still hide real edits: newline and line-ending changes.
            let chunk = if a == b {
                newline_diff(&label, before.as_deref(), after.as_deref())
            } else {
                unified_diff(&a, &b, &format!("a/{label}"), &format!("b/{label}"))
            };
            if !append_chunk(&mut out, &mut lines, &chunk) { return Some(out); }
        }
        if skipped > 0 {
            let note = format!("… [{skipped} file(s) skipped: too large or too deep]\n");
            if !append_chunk(&mut out, &mut lines, &note) { break; }
        }
    }
    if out.is_empty() { None } else { Some(out) }
}

/// Diff for changes the line-based comparison sees as identical: missing trailing
/// newline, line-ending changes, and empty file creation/deletion.
fn newline_diff(label: &str, before: Option<&str>, after: Option<&str>) -> String {
    let mut out = format!("--- a/{label}\n+++ b/{label}\n");
    match (before, after) {
        (None, Some("")) => out.push_str("@@ -0,0 +0,0 @@\n(created empty file)\n"),
        (Some(""), None) => out.push_str("@@ -1,0 +0,0 @@\n(deleted empty file)\n"),
        (Some(before), Some(after)) => {
            let last_no = before.lines().count().max(1);
            let last = after.lines().last().unwrap_or("");
            out.push_str(&format!("@@ -{last_no} +{last_no} @@\n"));
            if before != after && before.replace("\r\n", "\n") == after.replace("\r\n", "\n") {
                let from = if before.contains("\r\n") { "CRLF" } else { "LF" };
                let to = if after.contains("\r\n") { "CRLF" } else { "LF" };
                out.push_str(&format!(" {last}\n\\ line endings: {from} -> {to}\n"));
            } else {
                // The marker follows the side that lacks the trailing newline.
                out.push_str(&format!("-{last}\n"));
                if !before.ends_with('\n') {
                    out.push_str("\\ No newline at end of file\n");
                }
                out.push_str(&format!("+{last}\n"));
                if !after.ends_with('\n') {
                    out.push_str("\\ No newline at end of file\n");
                }
            }
        }
        _ => {}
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

    use std::time::{SystemTime, UNIX_EPOCH};

    fn lines(s: &str) -> Vec<String> { s.lines().map(str::to_owned).collect() }

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "rivo-diff-{tag}-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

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
        assert!(watched.iter().any(|w| w.before.as_deref() == Some("hello\n")), "{watched:?}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn build_shows_newline_change_direction() {
        let dir = temp_dir("newline");
        let path = dir.join("f.txt");
        // Newline removed: the marker must follow the "+" row.
        std::fs::write(&path, "x").unwrap();
        let w = Watched::file(path.clone(), "f.txt".into(), Some("x\n".into()));
        let diff = build(&[w]).unwrap();
        let rows: Vec<_> = diff.lines().collect();
        let plus = rows.iter().position(|l| l.starts_with("+x")).unwrap();
        assert!(rows.get(plus + 1).is_some_and(|l| l.starts_with("\\ No newline")), "{diff}");
        assert!(!rows[..plus].iter().any(|l| l.starts_with("\\ No newline")), "{diff}");
        // Newline added: the marker must follow the "-" row.
        std::fs::write(&path, "x\n").unwrap();
        let w = Watched::file(path.clone(), "f.txt".into(), Some("x".into()));
        let diff = build(&[w]).unwrap();
        let rows: Vec<_> = diff.lines().collect();
        let minus = rows.iter().position(|l| l.starts_with("-x")).unwrap();
        assert!(rows.get(minus + 1).is_some_and(|l| l.starts_with("\\ No newline")), "{diff}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn build_reports_empty_file_creation_and_deletion() {
        let dir = temp_dir("empty");
        let path = dir.join("e.txt");
        std::fs::write(&path, "").unwrap();
        let w = Watched::file(path.clone(), "e.txt".into(), None);
        assert!(build(&[w]).unwrap().contains("(created empty file)"));
        std::fs::remove_file(&path).unwrap();
        let w = Watched::file(path.clone(), "e.txt".into(), Some("".into()));
        assert!(build(&[w]).unwrap().contains("(deleted empty file)"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn build_expands_new_destination_directory() {
        let dir = temp_dir("dest");
        let dest = dir.join("copied");
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::write(dest.join("a.txt"), "hello\n").unwrap();
        let w = Watched::dir(dest, "copied".into(), 0);
        let diff = build(&[w]).unwrap();
        assert!(diff.contains("--- a/copied/a.txt"), "{diff}");
        assert!(diff.contains("+hello"), "{diff}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn directory_snapshots_include_hidden_deep_files_but_not_symlinks() {
        use crate::settings::AgentMode;
        use crate::tools::ToolContext;
        use serde_json::json;
        let dir = temp_dir("collect");
        let sub = dir.join(".hidden");
        std::fs::create_dir_all(sub.join("deep")).unwrap();
        std::fs::write(sub.join("deep").join("file.txt"), "inner\n").unwrap();
        let outside = dir.join("outside.txt");
        std::fs::write(&outside, "secret\n").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, sub.join("link.txt")).unwrap();
        let ctx = ToolContext::new(dir.clone(), AgentMode::Agent, Vec::new());
        let watched = watch(&ctx, "delete_file", &json!({"path":".hidden","recursive":true}));
        assert!(watched.iter().any(|w| w.before.as_deref() == Some("inner\n")), "{watched:?}");
        assert!(!watched.iter().any(|w| w.label.contains("link.txt")), "{watched:?}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn newline_diff_uses_the_real_last_line_number() {
        let d = newline_diff("f", Some("a\nb\nc"), Some("a\nb\nc\n"));
        assert!(d.contains("@@ -3 +3 @@\n"), "{d}");
        assert!(d.contains("-c\n\\ No newline at end of file\n+c\n"), "{d}");
    }

    #[test]
    fn newline_diff_distinguishes_line_ending_direction() {
        let to_lf = newline_diff("f", Some("a\r\nb\r\n"), Some("a\nb\n"));
        assert!(to_lf.contains("line endings: CRLF -> LF"), "{to_lf}");
        let to_crlf = newline_diff("f", Some("a\nb\n"), Some("a\r\nb\r\n"));
        assert!(to_crlf.contains("line endings: LF -> CRLF"), "{to_crlf}");
        assert_ne!(to_lf, to_crlf);
    }

    #[test]
    fn build_finds_files_added_to_an_existing_directory() {
        let dir = temp_dir("existing");
        let dest = dir.join("dest");
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::write(dest.join("old.txt"), "old\n").unwrap();
        let watched = watch(
            &crate::tools::ToolContext::new(dir.clone(), crate::settings::AgentMode::Agent, Vec::new()),
            "copy_file",
            &serde_json::json!({"from":"src","to":"dest","recursive":true}),
        );
        std::fs::write(dest.join("new.txt"), "new\n").unwrap();
        let diff = build(&watched).unwrap();
        assert!(diff.contains("--- a/dest/new.txt"), "{diff}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn build_notices_skipped_large_files() {
        let dir = temp_dir("skipped");
        let w = Watched { path: dir.clone(), label: "dir".into(), before: None, is_dir: true, skipped: 2 };
        let diff = build(&[w]).unwrap();
        assert!(diff.contains("2 file(s) skipped"), "{diff}");
        std::fs::remove_dir_all(&dir).ok();
    }
}
