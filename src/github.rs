use base64::Engine;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use tracing::{debug, error, info};

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct PullRequestInfo {
    pub owner: String,
    pub repo: String,
    pub full_name: String,
    pub number: i64,
    pub title: String,
    pub body: String,
    pub html_url: String,
    pub diff_url: String,
    pub head_sha: String,
    #[serde(default)]
    pub head_ref: String,
}

pub async fn fetch_diff(token: &str, diff_url: &str) -> Result<String, reqwest::Error> {
    debug!("Fetching diff from: {}", diff_url);
    let client = Client::new();
    let response = client
        .get(diff_url)
        .header("Authorization", format!("Bearer {}", token))
        .header("Accept", "application/vnd.github.v3.diff")
        .header("User-Agent", "code-review-bot")
        .send()
        .await?;

    let diff = response.text().await?;
    debug!("Diff length: {} bytes", diff.len());
    Ok(diff)
}

pub async fn fetch_file_content(
    token: &str,
    owner: &str,
    repo: &str,
    path: &str,
    ref_sha: &str,
) -> Result<String, reqwest::Error> {
    let url = format!(
        "https://api.github.com/repos/{}/{}/contents/{}?ref={}",
        owner, repo, path, ref_sha
    );
    let client = Client::new();
    let response = client
        .get(&url)
        .header("Authorization", format!("Bearer {}", token))
        .header("Accept", "application/vnd.github.v3+json")
        .header("User-Agent", "code-review-bot")
        .send()
        .await?;

    #[derive(Deserialize)]
    struct FileResponse {
        content: Option<String>,
        encoding: Option<String>,
    }

    let file_resp: FileResponse = response.json().await?;
    match file_resp.content {
        Some(content) if file_resp.encoding.as_deref() == Some("base64") => {
            let engine = base64::engine::general_purpose::STANDARD;
            Ok(engine.decode(&content.replace('\n', "")).map_or_else(
                |_| String::from_utf8_lossy(&content.as_bytes()).to_string(),
                |bytes| String::from_utf8_lossy(&bytes).to_string(),
            ))
        }
        Some(content) => Ok(content),
        None => Ok(String::new()),
    }
}

pub async fn post_review_comment(
    token: &str,
    owner: &str,
    repo: &str,
    pr_number: i64,
    commit_id: &str,
    body: &str,
) -> Result<(), reqwest::Error> {
    let url = format!(
        "https://api.github.com/repos/{}/{}/pulls/{}/reviews",
        owner, repo, pr_number
    );

    #[derive(Serialize)]
    struct ReviewRequest {
        commit_id: String,
        body: String,
        event: String,
    }

    let review = ReviewRequest {
        commit_id: commit_id.to_string(),
        body: body.to_string(),
        event: "COMMENT".to_string(),
    };

    let client = Client::new();
    let response = client
        .post(&url)
        .header("Authorization", format!("Bearer {}", token))
        .header("Accept", "application/vnd.github.v3+json")
        .header("User-Agent", "code-review-bot")
        .json(&review)
        .send()
        .await?;

    if response.status().is_success() {
        info!("Review comment posted successfully on PR #{}", pr_number);
    } else {
        let status = response.status();
        let text = response.text().await.unwrap_or_default();
        error!("Failed to post review comment: {} - {}", status, text);
    }

    Ok(())
}

pub async fn post_inline_comment(
    token: &str,
    owner: &str,
    repo: &str,
    pr_number: i64,
    commit_id: &str,
    path: &str,
    position: i64,
    body: &str,
) -> Result<(), reqwest::Error> {
    let url = format!(
        "https://api.github.com/repos/{}/{}/pulls/{}/comments",
        owner, repo, pr_number
    );

    #[derive(Serialize)]
    struct CommentRequest {
        body: String,
        commit_id: String,
        path: String,
        position: i64,
    }

    let comment = CommentRequest {
        body: body.to_string(),
        commit_id: commit_id.to_string(),
        path: path.to_string(),
        position,
    };

    let client = Client::new();
    let response = client
        .post(&url)
        .header("Authorization", format!("Bearer {}", token))
        .header("Accept", "application/vnd.github.v3+json")
        .header("User-Agent", "code-review-bot")
        .json(&comment)
        .send()
        .await?;

    if !response.status().is_success() {
        let status = response.status();
        let text = response.text().await.unwrap_or_default();
        error!("Failed to post inline comment: {} - {}", status, text);
    }

    Ok(())
}

pub async fn create_blob(
    token: &str,
    owner: &str,
    repo: &str,
    content: &str,
) -> Result<String, reqwest::Error> {
    let url = format!("https://api.github.com/repos/{}/{}/git/blobs", owner, repo);
    let engine = base64::engine::general_purpose::STANDARD;
    let content_base64 = engine.encode(content);

    #[derive(Serialize)]
    struct BlobRequest {
        content: String,
        encoding: String,
    }

    let req = BlobRequest {
        content: content_base64,
        encoding: "base64".to_string(),
    };

    #[derive(Deserialize)]
    struct BlobResponse {
        sha: String,
    }

    let client = Client::new();
    let response = client
        .post(&url)
        .header("Authorization", format!("Bearer {}", token))
        .header("Accept", "application/vnd.github.v3+json")
        .header("User-Agent", "code-review-bot")
        .json(&req)
        .send()
        .await?;

    let blob_resp: BlobResponse = response.json().await?;
    debug!("Created blob with SHA: {}", blob_resp.sha);
    Ok(blob_resp.sha)
}

pub async fn get_commit_tree_sha(
    token: &str,
    owner: &str,
    repo: &str,
    commit_sha: &str,
) -> Result<String, reqwest::Error> {
    let url = format!(
        "https://api.github.com/repos/{}/{}/git/commits/{}",
        owner, repo, commit_sha
    );

    #[derive(Deserialize)]
    struct CommitResponse {
        tree: TreeRef,
    }

    #[derive(Deserialize)]
    struct TreeRef {
        sha: String,
    }

    let client = Client::new();
    let response = client
        .get(&url)
        .header("Authorization", format!("Bearer {}", token))
        .header("Accept", "application/vnd.github.v3+json")
        .header("User-Agent", "code-review-bot")
        .send()
        .await?;

    let commit_resp: CommitResponse = response.json().await?;
    debug!("Commit {} has tree SHA: {}", commit_sha, commit_resp.tree.sha);
    Ok(commit_resp.tree.sha)
}

pub async fn create_tree_with_file(
    token: &str,
    owner: &str,
    repo: &str,
    base_tree_sha: &str,
    path: &str,
    blob_sha: &str,
) -> Result<String, reqwest::Error> {
    let url = format!("https://api.github.com/repos/{}/{}/git/trees", owner, repo);

    #[derive(Serialize)]
    struct TreeEntry {
        path: String,
        mode: String,
        #[serde(rename = "type")]
        file_type: String,
        sha: String,
    }

    #[derive(Serialize)]
    struct TreeRequest {
        base_tree: String,
        tree: Vec<TreeEntry>,
    }

    #[derive(Deserialize)]
    struct TreeResponse {
        sha: String,
    }

    let req = TreeRequest {
        base_tree: base_tree_sha.to_string(),
        tree: vec![TreeEntry {
            path: path.to_string(),
            mode: "100644".to_string(),
            file_type: "blob".to_string(),
            sha: blob_sha.to_string(),
        }],
    };

    let client = Client::new();
    let response = client
        .post(&url)
        .header("Authorization", format!("Bearer {}", token))
        .header("Accept", "application/vnd.github.v3+json")
        .header("User-Agent", "code-review-bot")
        .json(&req)
        .send()
        .await?;

    let tree_resp: TreeResponse = response.json().await?;
    debug!("Created tree with SHA: {}", tree_resp.sha);
    Ok(tree_resp.sha)
}

pub async fn create_commit(
    token: &str,
    owner: &str,
    repo: &str,
    message: &str,
    tree_sha: &str,
    parents: &[&str],
) -> Result<String, reqwest::Error> {
    let url = format!("https://api.github.com/repos/{}/{}/git/commits", owner, repo);

    #[derive(Serialize)]
    struct CommitRequest<'a> {
        message: String,
        tree: String,
        parents: Vec<&'a str>,
    }

    #[derive(Deserialize)]
    struct CommitResponse {
        sha: String,
    }

    let req = CommitRequest {
        message: message.to_string(),
        tree: tree_sha.to_string(),
        parents: parents.to_vec(),
    };

    let client = Client::new();
    let response = client
        .post(&url)
        .header("Authorization", format!("Bearer {}", token))
        .header("Accept", "application/vnd.github.v3+json")
        .header("User-Agent", "code-review-bot")
        .json(&req)
        .send()
        .await?;

    let commit_resp: CommitResponse = response.json().await?;
    info!("Created commit with SHA: {}", commit_resp.sha);
    Ok(commit_resp.sha)
}

pub async fn update_branch_ref(
    token: &str,
    owner: &str,
    repo: &str,
    branch: &str,
    commit_sha: &str,
) -> Result<(), reqwest::Error> {
    let url = format!(
        "https://api.github.com/repos/{}/{}/git/refs/heads/{}",
        owner, repo, branch
    );

    #[derive(Serialize)]
    struct UpdateRefRequest {
        sha: String,
        force: bool,
    }

    let req = UpdateRefRequest {
        sha: commit_sha.to_string(),
        force: false,
    };

    let client = Client::new();
    let response = client
        .patch(&url)
        .header("Authorization", format!("Bearer {}", token))
        .header("Accept", "application/vnd.github.v3+json")
        .header("User-Agent", "code-review-bot")
        .json(&req)
        .send()
        .await?;

    if response.status().is_success() {
        info!("Updated branch {} to commit {}", branch, commit_sha);
    } else {
        let status = response.status();
        let text = response.text().await.unwrap_or_default();
        error!("Failed to update branch: {} - {}", status, text);
    }

    Ok(())
}

pub async fn get_pr_branch_name(
    token: &str,
    owner: &str,
    repo: &str,
    pr_number: i64,
) -> Result<String, reqwest::Error> {
    let url = format!(
        "https://api.github.com/repos/{}/{}/pulls/{}",
        owner, repo, pr_number
    );

    #[derive(Deserialize)]
    struct PrResponse {
        head: HeadInfo,
    }

    #[derive(Deserialize)]
    struct HeadInfo {
        #[serde(rename = "ref")]
        ref_field: Option<String>,
        label: Option<String>,
    }

    let client = Client::new();
    let response = client
        .get(&url)
        .header("Authorization", format!("Bearer {}", token))
        .header("Accept", "application/vnd.github.v3+json")
        .header("User-Agent", "code-review-bot")
        .send()
        .await?;

    let pr_resp: PrResponse = response.json().await?;
    let branch = pr_resp
        .head
        .ref_field
        .or(pr_resp.head.label)
        .unwrap_or_else(|| "main".to_string());

    let branch = if branch.contains(':') {
        branch.split(':').nth(1).unwrap_or(&branch).to_string()
    } else {
        branch
    };

    debug!("PR #{} branch name: {}", pr_number, branch);
    Ok(branch)
}
