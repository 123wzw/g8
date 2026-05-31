use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tokio::sync::Semaphore;
use tokio::time::{timeout, Duration};
use tracing::{debug, error, info, warn};

use crate::parser::{CodeContext, FileChange};

const LLM_TIMEOUT_SECS: u64 = 300;
const MAX_LLM_CONCURRENCY: usize = 2;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReviewComment {
    pub category: String,
    pub severity: String,
    pub file: String,
    pub line: Option<usize>,
    pub message: String,
    pub source: String,
    #[serde(default)]
    pub suggested_fix: Option<String>,
    #[serde(skip)]
    pub fix_id: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OllamaRequest {
    pub model: String,
    pub prompt: String,
    pub stream: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OllamaResponse {
    pub response: String,
}

#[derive(Clone)]
pub struct LlmConcurrencyGuard {
    semaphore: Arc<Semaphore>,
}

impl LlmConcurrencyGuard {
    pub fn new(max_concurrency: usize) -> Self {
        Self {
            semaphore: Arc::new(Semaphore::new(max_concurrency)),
        }
    }

    pub async fn acquire(&self) -> tokio::sync::SemaphorePermit<'_> {
        self.semaphore.acquire().await.expect("semaphore closed")
    }
}

pub async fn review_with_llm(
    guard: &LlmConcurrencyGuard,
    base_url: &str,
    model: &str,
    diff: &str,
    contexts: &[(FileChange, Vec<CodeContext>)],
) -> Result<Vec<ReviewComment>, String> {
    let _permit = guard.acquire().await;
    info!("LLM semaphore permit acquired, starting review");

    let result = timeout(
        Duration::from_secs(LLM_TIMEOUT_SECS),
        review_with_llm_inner(base_url, model, diff, contexts),
    )
    .await;

    match result {
        Ok(Ok(comments)) => {
            info!("LLM review completed, {} comments", comments.len());
            Ok(comments)
        }
        Ok(Err(e)) => {
            error!("LLM review failed: {}", e);
            Err(e)
        }
        Err(_) => {
            warn!("LLM review timed out after {}s", LLM_TIMEOUT_SECS);
            Err(format!("LLM review timed out after {}s", LLM_TIMEOUT_SECS))
        }
    }
}

async fn review_with_llm_inner(
    base_url: &str,
    model: &str,
    diff: &str,
    contexts: &[(FileChange, Vec<CodeContext>)],
) -> Result<Vec<ReviewComment>, String> {
    let prompt = build_review_prompt(diff, contexts);
    debug!("Sending review prompt to Ollama ({} chars)", prompt.len());

    let url = format!("{}/api/generate", base_url);
    let request_body = OllamaRequest {
        model: model.to_string(),
        prompt,
        stream: false,
    };

    let client = reqwest::Client::new();
    let response = client
        .post(&url)
        .json(&request_body)
        .send()
        .await
        .map_err(|e| format!("Ollama request failed: {}", e))?;

    if !response.status().is_success() {
        let status = response.status();
        let text = response.text().await.unwrap_or_default();
        return Err(format!("Ollama returned {}: {}", status, text));
    }

    let ollama_resp: OllamaResponse = response
        .json()
        .await
        .map_err(|e| format!("Failed to parse Ollama response: {}", e))?;

    parse_llm_response(&ollama_resp.response)
}

fn build_review_prompt(diff: &str, contexts: &[(FileChange, Vec<CodeContext>)]) -> String {
    let mut prompt = String::from(
        r#"You are an expert code reviewer. Analyze the following code changes and provide review comments.

Focus on:
1. Logic errors and bugs
2. Performance issues
3. Security vulnerabilities
4. Code style and best practices
5. Potential race conditions or concurrency issues

For each issue found, respond in this exact JSON format:
{
  "category": "logic_error|performance|security|style|concurrency",
  "severity": "critical|warning|info",
  "file": "filename",
  "line": line_number_or_null,
  "message": "description of the issue",
  "suggested_fix": "unified diff format patch (starting with --- and +++) or null"
}

The suggested_fix field must contain a complete unified diff that can be applied to fix the issue.
Include the full context of the change in the patch.

Respond with a JSON array of issues. If no issues found, respond with an empty array.

Here is the diff:
"#,
    );

    prompt.push_str(diff);
    prompt.push_str("\n\nHere is the extracted code context:\n\n");

    for (file, ctxs) in contexts {
        prompt.push_str(&format!("=== {} ===\n", file.filename));
        for ctx in ctxs {
            prompt.push_str(&format!(
                "[{}: {} (lines {}-{})]\n{}\n\n",
                ctx.kind, ctx.name, ctx.start_line, ctx.end_line, ctx.source
            ));
        }
    }

    prompt
}

fn parse_llm_response(response: &str) -> Result<Vec<ReviewComment>, String> {
    let trimmed = response.trim();

    let json_str = if trimmed.starts_with('[') {
        trimmed.to_string()
    } else if trimmed.starts_with("```") {
        let start = trimmed.find('[').unwrap_or(0);
        let end = trimmed.rfind(']').map(|i| i + 1).unwrap_or(trimmed.len());
        trimmed[start..end].to_string()
    } else {
        let start = trimmed.find('[').unwrap_or(0);
        let end = trimmed.rfind(']').map(|i| i + 1).unwrap_or(trimmed.len());
        if start < end {
            trimmed[start..end].to_string()
        } else {
            return Ok(Vec::new());
        }
    };

    match serde_json::from_str::<Vec<ReviewComment>>(&json_str) {
        Ok(mut comments) => {
            for comment in &mut comments {
                comment.fix_id = if comment.suggested_fix.is_some() {
                    Some(uuid::Uuid::new_v4().to_string())
                } else {
                    None
                };
            }
            Ok(comments)
        }
        Err(e) => {
            debug!("Failed to parse LLM response as structured JSON: {}", e);
            debug!("Raw response: {}", response);
            Ok(vec![ReviewComment {
                category: "general".to_string(),
                severity: "info".to_string(),
                file: "*".to_string(),
                line: None,
                message: response.to_string(),
                source: "llm".to_string(),
                suggested_fix: None,
                fix_id: None,
            }])
        }
    }
}

pub fn merge_reviews(
    llm_reviews: &[ReviewComment],
    rule_matches: &[ReviewComment],
    base_url: &str,
) -> String {
    let mut all_comments: Vec<&ReviewComment> = Vec::new();
    all_comments.extend(llm_reviews.iter());
    all_comments.extend(rule_matches.iter());

    if all_comments.is_empty() {
        return "## 🤖 Automated Code Review\n\nNo issues found. The code looks good! ✅".to_string();
    }

    let mut body = String::from("## 🤖 Automated Code Review\n\n");

    let critical: Vec<_> = all_comments
        .iter()
        .filter(|c| c.severity == "critical")
        .collect();
    let warnings: Vec<_> = all_comments
        .iter()
        .filter(|c| c.severity == "warning")
        .collect();
    let info: Vec<_> = all_comments
        .iter()
        .filter(|c| c.severity == "info")
        .collect();

    if !critical.is_empty() {
        body.push_str(&format!("### 🔴 Critical Issues ({})\n\n", critical.len()));
        for c in &critical {
            body.push_str(&format_comment(c, base_url));
        }
    }

    if !warnings.is_empty() {
        body.push_str(&format!("### 🟡 Warnings ({})\n\n", warnings.len()));
        for c in &warnings {
            body.push_str(&format_comment(c, base_url));
        }
    }

    if !info.is_empty() {
        body.push_str(&format!("### 🔵 Info ({})\n\n", info.len()));
        for c in &info {
            body.push_str(&format_comment(c, base_url));
        }
    }

    body.push_str(&format!(
        "\n---\n*Review generated by code-review-bot | LLM: {} | Rules: {}*\n",
        llm_reviews.len(),
        rule_matches.len()
    ));

    body
}

fn format_comment(c: &ReviewComment, base_url: &str) -> String {
    let line_info = c
        .line
        .map(|l| format!(":{}", l))
        .unwrap_or_default();
    let source_tag = if c.source == "rule" { "📋 Rule" } else { "🤖 LLM" };
    let mut result = format!(
        "- **[{}]** `{}{}` — {} _({})_\n",
        c.category, c.file, line_info, c.message, source_tag
    );

    if let (Some(fix), Some(fix_id)) = (&c.suggested_fix, &c.fix_id) {
        result.push_str("  <details>\n");
        result.push_str("    <summary>💡 Suggested Fix</summary>\n\n");
        result.push_str("    ```diff\n");
        for line in fix.lines().take(30) {
            result.push_str(&format!("    {}\n", line));
        }
        if fix.lines().count() > 30 {
            result.push_str("    ... (truncated)\n");
        }
        result.push_str("    ```\n\n");
        let apply_url = format!("{}/apply-fix/{}", base_url, fix_id);
        result.push_str(&format!(
            "    <a href=\"{}\"><img src=\"https://img.shields.io/badge/🚀_Apply_Suggestion-2ea44f?style=for-the-badge\" alt=\"Apply Suggestion\"/></a>\n",
            apply_url
        ));
        result.push_str("  </details>\n\n");
    }

    result
}

pub fn default_max_concurrency() -> usize {
    MAX_LLM_CONCURRENCY
}
