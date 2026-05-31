mod config;
mod fix;
mod github;
mod parser;
mod queue;
mod reviewer;
mod rules;
mod webhook;

use axum::{routing::get, routing::post, Router};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    dotenvy::dotenv().ok();

    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let github_token = std::env::var("GITHUB_TOKEN").expect("GITHUB_TOKEN must be set");
    let github_webhook_secret =
        std::env::var("GITHUB_WEBHOOK_SECRET").unwrap_or_else(|_| "secret".to_string());
    let ollama_base_url =
        std::env::var("OLLAMA_BASE_URL").unwrap_or_else(|_| "http://localhost:11434".to_string());
    let ollama_model =
        std::env::var("OLLAMA_MODEL").unwrap_or_else(|_| "codellama:7b".to_string());
    let rules_path = std::env::var("RULES_PATH").unwrap_or_else(|_| "rules/default.yaml".to_string());
    let listen_addr = std::env::var("LISTEN_ADDR").unwrap_or_else(|_| "0.0.0.0:3000".to_string());
    let redis_url =
        std::env::var("REDIS_URL").unwrap_or_else(|_| "redis://127.0.0.1:6379".to_string());
    let llm_max_concurrency: usize = std::env::var("LLM_MAX_CONCURRENCY")
        .unwrap_or_else(|_| "2".to_string())
        .parse()
        .unwrap_or(2);
    let llm_top_files: usize = std::env::var("LLM_TOP_FILES")
        .unwrap_or_else(|_| "5".to_string())
        .parse()
        .unwrap_or(5);
    let public_url = std::env::var("PUBLIC_URL").unwrap_or_else(|_| "http://localhost:3000".to_string());

    let app_config = config::AppConfig {
        github_token,
        github_webhook_secret,
        ollama_base_url,
        ollama_model,
        rules_path,
        redis_url,
        llm_max_concurrency,
        llm_top_files,
        public_url,
    };

    let state = config::AppState::new(app_config).await?;

    tracing::info!(
        "Loaded {} custom rules | LLM concurrency: {} | LLM top files: {} | Public URL: {}",
        state.rules.rule_count(),
        state.config.llm_max_concurrency,
        state.config.llm_top_files,
        state.config.public_url,
    );

    let app = Router::new()
        .route("/webhook", post(webhook::handle_webhook))
        .route("/health", get(webhook::health_check))
        .route("/apply-fix/:fix_id", post(webhook::handle_apply_fix))
        .with_state(state);

    let listener = tokio::net::TcpListener::bind(&listen_addr).await?;
    tracing::info!("🚀 Code Review Bot listening on {}", listen_addr);
    axum::serve(listener, app).await?;

    Ok(())
}
