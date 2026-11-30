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

/// Resolve and snapshot every file a tool is about to touch.
pub fn watch(ctx: &ToolContext, name: &str, args: &Value) -> Vec<Watched> {
    watched_paths(ctx, name, args)
        .into_iter()
        .map(|(path, label)| Watched { before: fs::read_to_string(&path).ok(), path, label })
        .collect()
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
        let chunk = unified_diff(&a, &b, &format!("a/{}", w.label), &format!("b/{}", w.label));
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
    for (first, last) in groups {
        let start = first.saturating_sub(CONTEXT);
        let end = (last + CONTEXT + 1).min(ops.len());
        let old_before = ops[..start].iter().filter(|(c, _)| *c != '+').count();
        let new_before = ops[..start].iter().filter(|(c, _)| *c != '-').count();
        let old_count = ops[start..end].iter().filter(|(c, _)| *c != '+').count();
        let new_count = ops[start..end].iter().filter(|(c, _)| *c != '-').count();
        out.push_str(&format!("@@ -{},{} +{},{} @@\n", old_before + 1, old_count, new_before + 1, new_count));
        for (c, text) in &ops[start..end] { out.push_str(&format!("{c}{text}\n")); }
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
}
