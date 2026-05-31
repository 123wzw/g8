use regex::Regex;
use serde::{Deserialize, Serialize};
use tracing::{debug, info, warn};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PatchHunk {
    pub old_start: usize,
    pub old_lines: usize,
    pub new_start: usize,
    pub new_lines: usize,
    pub context_old: Vec<String>,
    pub removed: Vec<String>,
    pub added: Vec<String>,
    pub context_new: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ParsedPatch {
    pub old_file: String,
    pub new_file: String,
    pub hunks: Vec<PatchHunk>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StoredFix {
    pub id: String,
    pub repo_owner: String,
    pub repo_name: String,
    pub pr_number: i64,
    pub commit_sha: String,
    pub filename: String,
    pub patch: String,
    pub message: String,
    pub category: String,
    pub severity: String,
    pub applied: bool,
    pub applied_at: Option<chrono::DateTime<chrono::Utc>>,
    pub applied_commit_sha: Option<String>,
    pub created_at: chrono::DateTime<chrono::Utc>,
}

pub fn parse_unified_diff(diff: &str) -> Result<ParsedPatch, String> {
    let lines: Vec<&str> = diff.lines().collect();
    if lines.is_empty() {
        return Err("Empty diff".to_string());
    }

    let mut old_file = String::new();
    let mut new_file = String::new();
    let mut hunks: Vec<PatchHunk> = Vec::new();

    let header_re = Regex::new(r"^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@").unwrap();
    let mut i = 0;

    while i < lines.len() {
        let line = lines[i];
        if line.starts_with("--- a/") {
            old_file = line.trim_start_matches("--- a/").to_string();
        } else if line.starts_with("--- ") {
            old_file = line.trim_start_matches("--- ").to_string();
        } else if line.starts_with("+++ b/") {
            new_file = line.trim_start_matches("+++ b/").to_string();
        } else if line.starts_with("+++ ") {
            new_file = line.trim_start_matches("+++ ").to_string();
        } else if line.starts_with("@@") {
            if let Some(caps) = header_re.captures(line) {
                let old_start: usize = caps[1].parse().unwrap_or(1);
                let old_lines: usize = caps.get(2).and_then(|m| m.as_str().parse().ok()).unwrap_or(1);
                let new_start: usize = caps[3].parse().unwrap_or(1);
                let new_lines: usize = caps.get(4).and_then(|m| m.as_str().parse().ok()).unwrap_or(1);

                let mut hunk = PatchHunk {
                    old_start,
                    old_lines,
                    new_start,
                    new_lines,
                    context_old: Vec::new(),
                    removed: Vec::new(),
                    added: Vec::new(),
                    context_new: Vec::new(),
                };

                i += 1;
                let mut section = "context";
                while i < lines.len() && !lines[i].starts_with("@@") && !lines[i].starts_with("diff --git") {
                    let line = lines[i];
                    if line.is_empty() {
                        i += 1;
                        continue;
                    }
                    match line.chars().next() {
                        Some('-') => {
                            section = "removed";
                            hunk.removed.push(line[1..].to_string());
                        }
                        Some('+') => {
                            section = "added";
                            hunk.added.push(line[1..].to_string());
                        }
                        Some(' ') => {
                            if section == "context" || section == "removed" {
                                hunk.context_old.push(line[1..].to_string());
                            } else {
                                hunk.context_new.push(line[1..].to_string());
                            }
                        }
                        Some('\\') => {
                        }
                        _ => break,
                    }
                    i += 1;
                }
                hunks.push(hunk);
                continue;
            }
        } else if line.starts_with("diff --git") {
            break;
        }
        i += 1;
    }

    if hunks.is_empty() {
        return Err("No hunks found in diff".to_string());
    }

    Ok(ParsedPatch {
        old_file,
        new_file,
        hunks,
    })
}

pub fn apply_patch(original: &str, patch: &ParsedPatch) -> Result<String, String> {
    let original_lines: Vec<String> = original.lines().map(|s| s.to_string()).collect();
    let mut result = Vec::new();
    let mut line_idx = 0;

    for (hunk_idx, hunk) in patch.hunks.iter().enumerate() {
        debug!("Applying hunk {}: old_start={}, new_start={}", hunk_idx, hunk.old_start, hunk.new_start);

        while line_idx < hunk.old_start.saturating_sub(1) && line_idx < original_lines.len() {
            result.push(original_lines[line_idx].clone());
            line_idx += 1;
        }

        let mut old_pos = hunk.old_start.saturating_sub(1);

        for ctx_line in &hunk.context_old {
            if old_pos >= original_lines.len() || &original_lines[old_pos] != ctx_line {
                warn!("Context mismatch at line {}: expected '{}', got '{}'",
                    old_pos + 1,
                    ctx_line,
                    if old_pos < original_lines.len() { &original_lines[old_pos] } else { "<EOF>" }
                );
                return Err(format!(
                    "Failed to apply patch: context mismatch at hunk {} (line {})",
                    hunk_idx,
                    hunk.old_start
                ));
            }
            result.push(original_lines[old_pos].clone());
            old_pos += 1;
            line_idx += 1;
        }

        for rm_line in &hunk.removed {
            if old_pos >= original_lines.len() || &original_lines[old_pos] != rm_line {
                return Err(format!(
                    "Failed to apply patch: removal mismatch at line {}: expected '{}', got '{}'",
                    old_pos + 1,
                    rm_line,
                    if old_pos < original_lines.len() { &original_lines[old_pos] } else { "<EOF>" }
                ));
            }
            old_pos += 1;
            line_idx += 1;
        }

        for add_line in &hunk.added {
            result.push(add_line.clone());
        }

        for ctx_line in &hunk.context_new {
            if old_pos >= original_lines.len() || &original_lines[old_pos] != ctx_line {
                return Err(format!(
                    "Failed to apply patch: context mismatch at hunk {} (line {})",
                    hunk_idx,
                    hunk.new_start
                ));
            }
            result.push(original_lines[old_pos].clone());
            old_pos += 1;
            line_idx += 1;
        }
    }

    while line_idx < original_lines.len() {
        result.push(original_lines[line_idx].clone());
        line_idx += 1;
    }

    let mut result_str = result.join("\n");
    if original.ends_with('\n') {
        result_str.push('\n');
    }

    Ok(result_str)
}

pub fn validate_patch(patch: &str) -> Result<ParsedPatch, String> {
    let parsed = parse_unified_diff(patch)?;
    if parsed.old_file.is_empty() && parsed.new_file.is_empty() {
        return Err("Patch has no file information".to_string());
    }
    Ok(parsed)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GitTreeEntry {
    pub path: String,
    pub mode: String,
    pub file_type: String,
    pub sha: String,
}

pub async fn create_commit_from_patch(
    token: &str,
    owner: &str,
    repo: &str,
    branch: &str,
    base_sha: &str,
    filename: &str,
    patch: &str,
    original_content: &str,
    commit_message: &str,
) -> Result<String, String> {
    let parsed_patch = validate_patch(patch)?;
    let new_content = apply_patch(original_content, &parsed_patch)?;

    if new_content == *original_content {
        return Err("Patch resulted in no changes".to_string());
    }

    let blob_sha = crate::github::create_blob(token, owner, repo, &new_content).await
        .map_err(|e| format!("Failed to create blob: {}", e))?;

    let base_tree_sha = crate::github::get_commit_tree_sha(token, owner, repo, base_sha).await
        .map_err(|e| format!("Failed to get base tree: {}", e))?;

    let new_tree_sha = crate::github::create_tree_with_file(
        token, owner, repo, &base_tree_sha, filename, &blob_sha,
    ).await.map_err(|e| format!("Failed to create tree: {}", e))?;

    let new_commit_sha = crate::github::create_commit(
        token, owner, repo, commit_message, &new_tree_sha, &[base_sha],
    ).await.map_err(|e| format!("Failed to create commit: {}", e))?;

    crate::github::update_branch_ref(token, owner, repo, branch, &new_commit_sha).await
        .map_err(|e| format!("Failed to update branch: {}", e))?;

    info!("Successfully created commit {} on branch {}", new_commit_sha, branch);
    Ok(new_commit_sha)
}

pub async fn apply_suggested_fix(
    token: &str,
    fix: &StoredFix,
    branch: &str,
) -> Result<String, String> {
    let original_content = crate::github::fetch_file_content(
        token, &fix.repo_owner, &fix.repo_name, &fix.filename, &fix.commit_sha,
    ).await.map_err(|e| format!("Failed to fetch original file: {}", e))?;

    let commit_msg = format!(
        "fix: {} - {} [auto-applied]\n\nThis commit was auto-generated by code-review-bot.\nFixes: {} (severity: {})",
        fix.filename, fix.category, fix.message, fix.severity
    );

    create_commit_from_patch(
        token, &fix.repo_owner, &fix.repo_name, branch,
        &fix.commit_sha, &fix.filename, &fix.patch, &original_content, &commit_msg,
    ).await
}
