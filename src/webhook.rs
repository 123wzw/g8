use axum::{
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use hmac::{Hmac, Mac};
use sha2::Sha256;
use sqlx::Row;
use tracing::{error, info, warn};

use crate::config::AppState;
use crate::fix::StoredFix;
use crate::github::PullRequestInfo;
use crate::queue::ReviewTask;

type HmacSha256 = Hmac<Sha256>;

#[derive(serde::Deserialize)]
pub struct WebhookPayload {
    action: String,
    number: i64,
    #[serde(rename = "pull_request")]
    pull_request: Option<PullRequest>,
    repository: Option<Repository>,
}

#[derive(serde::Deserialize)]
struct PullRequest {
    number: i64,
    title: String,
    body: Option<String>,
    html_url: String,
    diff_url: String,
    head: Head,
}

#[derive(serde::Deserialize)]
struct Head {
    sha: String,
    #[serde(rename = "ref")]
    ref_name: Option<String>,
    label: Option<String>,
}

#[derive(serde::Deserialize)]
struct Repository {
    full_name: String,
    name: String,
    owner: Owner,
}

#[derive(serde::Deserialize)]
struct Owner {
    login: String,
}

fn verify_signature(payload: &[u8], signature: &str, secret: &str) -> bool {
    let mut mac = match HmacSha256::new_from_slice(secret.as_bytes()) {
        Ok(mac) => mac,
        Err(_) => return false,
    };
    mac.update(payload);
    let result = mac.finalize();
    let code_bytes = result.into_bytes();
    let expected = hex::encode(code_bytes.as_slice());
    signature == format!("sha256={}", expected)
}

pub async fn handle_webhook(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<StatusCode, StatusCode> {
    let signature = headers
        .get("X-Hub-Signature-256")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");

    if !verify_signature(&body, signature, &state.config.github_webhook_secret) {
        error!("Invalid webhook signature");
        return Err(StatusCode::UNAUTHORIZED);
    }

    let event = headers
        .get("X-GitHub-Event")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");

    if event != "pull_request" {
        info!("Ignoring event: {}", event);
        return Ok(StatusCode::OK);
    }

    let payload: WebhookPayload = serde_json::from_slice(&body).map_err(|e| {
        error!("Failed to parse webhook payload: {}", e);
        StatusCode::BAD_REQUEST
    })?;

    if payload.action != "opened" && payload.action != "synchronize" && payload.action != "reopened" {
        info!("Ignoring PR action: {}", payload.action);
        return Ok(StatusCode::OK);
    }

    let pr = match payload.pull_request {
        Some(pr) => pr,
        None => return Ok(StatusCode::OK),
    };

    let repo = match payload.repository {
        Some(r) => r,
        None => return Ok(StatusCode::OK),
    };

    let head_ref = pr
        .head
        .ref_name
        .or(pr.head.label)
        .unwrap_or_else(|| "main".to_string());
    let head_ref = if head_ref.contains(':') {
        head_ref.split(':').nth(1).unwrap_or(&head_ref).to_string()
    } else {
        head_ref
    };

    let pr_info = PullRequestInfo {
        owner: repo.owner.login,
        repo: repo.name,
        full_name: repo.full_name,
        number: pr.number,
        title: pr.title,
        body: pr.body.unwrap_or_default(),
        html_url: pr.html_url,
        diff_url: pr.diff_url,
        head_sha: pr.head.sha,
        head_ref,
    };

    info!(
        "Processing PR #{}: {} in {} (branch: {})",
        pr_info.number, pr_info.title, pr_info.full_name, pr_info.head_ref
    );

    let task = ReviewTask {
        id: uuid::Uuid::new_v4().to_string(),
        pr_info,
        created_at: chrono::Utc::now(),
    };

    if let Err(e) = state.queue.enqueue(task).await {
        error!("Failed to enqueue review task: {}", e);
        return Err(StatusCode::INTERNAL_SERVER_ERROR);
    }

    let state_clone = state.clone();
    tokio::spawn(async move {
        run_queue_worker(state_clone).await;
    });

    Ok(StatusCode::OK)
}

async fn run_queue_worker(state: AppState) {
    match state.queue.dequeue().await {
        Ok(Some(task)) => {
            info!("Processing task {} for PR #{}", task.id, task.pr_info.number);
            if let Err(e) = process_pull_request(&state, &task.pr_info).await {
                error!("Failed to process PR #{}: {}", task.pr_info.number, e);
            }
            if let Err(e) = state.queue.complete(&task.id).await {
                error!("Failed to complete task {}: {}", task.id, e);
            }
        }
        Ok(None) => {
            debug_queue_state(&state).await;
        }
        Err(e) => {
            error!("Failed to dequeue task: {}", e);
        }
    }
}

async fn debug_queue_state(state: &AppState) {
    match state.queue.queue_depth().await {
        Ok(depth) => info!("Queue depth: {}", depth),
        Err(e) => warn!("Failed to get queue depth: {}", e),
    }
}

async fn process_pull_request(
    state: &AppState,
    pr_info: &PullRequestInfo,
) -> Result<(), String> {
    let diff = crate::github::fetch_diff(&state.config.github_token, &pr_info.diff_url)
        .await
        .map_err(|e| format!("Failed to fetch diff: {}", e))?;

    let mut files = crate::parser::parse_diff(&diff);

    let top_n = state.config.llm_top_files;
    let (llm_files, rule_only_files) = crate::parser::rank_files_by_significance(&mut files, top_n);

    let mut llm_contexts = Vec::new();
    for file in &llm_files {
        let contexts = crate::parser::extract_contexts(&file.filename, &file.content);
        llm_contexts.push((file.clone(), contexts));
    }

    let llm_diff: String = llm_files
        .iter()
        .map(|f| format!("diff --git a/{} b/{}\n{}", f.filename, f.filename, f.content))
        .collect::<Vec<_>>()
        .join("\n");

    let mut llm_reviews = match crate::reviewer::review_with_llm(
        &state.llm_guard,
        &state.config.ollama_base_url,
        &state.config.ollama_model,
        &llm_diff,
        &llm_contexts,
    )
    .await
    {
        Ok(reviews) => reviews,
        Err(e) => {
            warn!("LLM review failed, continuing with rule-only results: {}", e);
            vec![crate::reviewer::ReviewComment {
                category: "general".to_string(),
                severity: "warning".to_string(),
                file: "*".to_string(),
                line: None,
                message: format!("LLM review skipped: {}", e),
                source: "llm".to_string(),
                suggested_fix: None,
                fix_id: None,
            }]
        }
    };

    for comment in &mut llm_reviews {
        if let (Some(suggested_fix), Some(fix_id)) = (&comment.suggested_fix, &comment.fix_id) {
            if let Err(e) = sqlx::query(
                r#"
                INSERT INTO fixes
                    (fix_key, repo_owner, repo_name, pr_number, commit_sha, filename, patch, message, category, severity)
                VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
                ON CONFLICT (fix_key) DO NOTHING
                "#,
            )
            .bind(fix_id)
            .bind(&pr_info.owner)
            .bind(&pr_info.repo)
            .bind(pr_info.number)
            .bind(&pr_info.head_sha)
            .bind(&comment.file)
            .bind(suggested_fix)
            .bind(&comment.message)
            .bind(&comment.category)
            .bind(&comment.severity)
            .execute(&state.db)
            .await
            {
                warn!("Failed to store fix {}: {}", fix_id, e);
            } else {
                info!("Stored fix {} for PR #{}", fix_id, pr_info.number);
            }
        }
    }

    let all_files: Vec<_> = llm_files.iter().chain(rule_only_files.iter()).collect();
    let all_file_refs: Vec<crate::parser::FileChange> = all_files.iter().map(|f| (**f).clone()).collect();
    let rule_matches = state.rules.match_rules(&diff, &all_file_refs);

    let review_body = crate::reviewer::merge_reviews(&llm_reviews, &rule_matches, &state.config.public_url);

    crate::github::post_review_comment(
        &state.config.github_token,
        &pr_info.owner,
        &pr_info.repo,
        pr_info.number,
        &pr_info.head_sha,
        &review_body,
    )
    .await
    .map_err(|e| format!("Failed to post comment: {}", e))?;

    sqlx::query(
        r#"
        INSERT INTO reviews (repo_owner, repo_name, pr_number, commit_sha, review_body)
        VALUES ($1, $2, $3, $4, $5)
        "#,
    )
    .bind(&pr_info.owner)
    .bind(&pr_info.repo)
    .bind(pr_info.number)
    .bind(&pr_info.head_sha)
    .bind(&review_body)
    .execute(&state.db)
    .await
    .map_err(|e| format!("Failed to save review: {}", e))?;

    info!("Review posted for PR #{}", pr_info.number);
    Ok(())
}

pub async fn handle_apply_fix(
    State(state): State<AppState>,
    Path(fix_id): Path<String>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    info!("Received apply-fix request for fix_id: {}", fix_id);

    let fix_result = sqlx::query(
        r#"
        SELECT fix_key, repo_owner, repo_name, pr_number, commit_sha, filename, patch, message, category, severity, applied, applied_at, applied_commit_sha, created_at
        FROM fixes WHERE fix_key = $1
        "#,
    )
    .bind(&fix_id)
    .try_map(|row: sqlx::postgres::PgRow| -> Result<StoredFixRecord, sqlx::Error> {
        Ok(StoredFixRecord {
            fix_key: row.try_get("fix_key")?,
            repo_owner: row.try_get("repo_owner")?,
            repo_name: row.try_get("repo_name")?,
            pr_number: row.try_get("pr_number")?,
            commit_sha: row.try_get("commit_sha")?,
            filename: row.try_get("filename")?,
            patch: row.try_get("patch")?,
            message: row.try_get("message")?,
            category: row.try_get("category")?,
            severity: row.try_get("severity")?,
            applied: row.try_get("applied")?,
            applied_at: row.try_get("applied_at")?,
            applied_commit_sha: row.try_get("applied_commit_sha")?,
            created_at: row.try_get("created_at")?,
        })
    })
    .fetch_optional(&state.db)
    .await
    .map_err(|e| {
        error!("Failed to query fix: {}", e);
        StatusCode::INTERNAL_SERVER_ERROR
    })?;

    let fix = match fix_result {
        Some(f) => f,
        None => {
            return Err(StatusCode::NOT_FOUND);
        }
    };

    if fix.applied {
        return Ok(Json(serde_json::json!({
            "status": "already_applied",
            "fix_id": fix.fix_key,
            "commit_sha": fix.applied_commit_sha,
            "message": "This fix has already been applied."
        })));
    }

    let branch = match crate::github::get_pr_branch_name(
        &state.config.github_token,
        &fix.repo_owner,
        &fix.repo_name,
        fix.pr_number,
    )
    .await
    {
        Ok(b) => b,
        Err(e) => {
            error!("Failed to get branch name: {}", e);
            return Err(StatusCode::INTERNAL_SERVER_ERROR);
        }
    };

    let stored_fix = StoredFix {
        id: fix.fix_key.clone(),
        repo_owner: fix.repo_owner.clone(),
        repo_name: fix.repo_name.clone(),
        pr_number: fix.pr_number,
        commit_sha: fix.commit_sha.clone(),
        filename: fix.filename.clone(),
        patch: fix.patch.clone(),
        message: fix.message.clone(),
        category: fix.category.clone(),
        severity: fix.severity.clone(),
        applied: fix.applied,
        applied_at: fix.applied_at,
        applied_commit_sha: fix.applied_commit_sha.clone(),
        created_at: fix.created_at,
    };

    let new_commit_sha = match crate::fix::apply_suggested_fix(
        &state.config.github_token,
        &stored_fix,
        &branch,
    )
    .await
    {
        Ok(sha) => sha,
        Err(e) => {
            error!("Failed to apply fix: {}", e);
            return Ok(Json(serde_json::json!({
                "status": "error",
                "fix_id": fix.fix_key,
                "message": format!("Failed to apply fix: {}", e)
            })));
        }
    };

    let now = chrono::Utc::now();
    if let Err(e) = sqlx::query(
        r#"
        UPDATE fixes SET applied = TRUE, applied_at = $1, applied_commit_sha = $2 WHERE fix_key = $3
        "#,
    )
    .bind(now)
    .bind(&new_commit_sha)
    .bind(&fix.fix_key)
    .execute(&state.db)
    .await
    {
        warn!("Failed to update fix status: {}", e);
    }

    info!(
        "Fix {} applied successfully, commit: {}",
        fix.fix_key, new_commit_sha
    );

    Ok(Json(serde_json::json!({
        "status": "success",
        "fix_id": fix.fix_key,
        "commit_sha": new_commit_sha,
        "branch": branch,
        "message": "Fix applied successfully! The commit has been pushed to the branch."
    })))
}

#[derive(Debug)]
struct StoredFixRecord {
    fix_key: String,
    repo_owner: String,
    repo_name: String,
    pr_number: i64,
    commit_sha: String,
    filename: String,
    patch: String,
    message: String,
    category: String,
    severity: String,
    applied: bool,
    applied_at: Option<chrono::DateTime<chrono::Utc>>,
    applied_commit_sha: Option<String>,
    created_at: chrono::DateTime<chrono::Utc>,
}

pub async fn health_check() -> Json<serde_json::Value> {
    Json(serde_json::json!({ "status": "ok" }))
}
