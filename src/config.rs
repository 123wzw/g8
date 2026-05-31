use axum::extract::FromRef;
use sqlx::postgres::PgPoolOptions;
use sqlx::PgPool;

use crate::queue::TaskQueue;
use crate::reviewer::LlmConcurrencyGuard;
use crate::rules::RuleSet;

const DEFAULT_LLM_TOP_FILES: usize = 5;

#[derive(Clone)]
pub struct AppState {
    pub db: PgPool,
    pub config: AppConfig,
    pub rules: RuleSet,
    pub queue: TaskQueue,
    pub llm_guard: LlmConcurrencyGuard,
}

#[derive(Clone)]
pub struct AppConfig {
    pub github_token: String,
    pub github_webhook_secret: String,
    pub ollama_base_url: String,
    pub ollama_model: String,
    pub rules_path: String,
    pub redis_url: String,
    pub llm_max_concurrency: usize,
    pub llm_top_files: usize,
    pub public_url: String,
}

impl FromRef<AppState> for PgPool {
    fn from_ref(state: &AppState) -> Self {
        state.db.clone()
    }
}

impl AppState {
    pub async fn new(config: AppConfig) -> Result<Self, Box<dyn std::error::Error>> {
        let db_url = std::env::var("DATABASE_URL")
            .unwrap_or_else(|_| "postgres://postgres:postgres@localhost/code_review_bot".to_string());

        let db = PgPoolOptions::new()
            .max_connections(10)
            .connect(&db_url)
            .await?;

        sqlx::query(
            r#"
            CREATE TABLE IF NOT EXISTS reviews (
                id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
                repo_owner TEXT NOT NULL,
                repo_name TEXT NOT NULL,
                pr_number INTEGER NOT NULL,
                commit_sha TEXT NOT NULL,
                review_body TEXT NOT NULL,
                created_at TIMESTAMPTZ DEFAULT NOW()
            )
            "#,
        )
        .execute(&db)
        .await?;

        sqlx::query(
            r#"
            CREATE TABLE IF NOT EXISTS fixes (
                id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
                fix_key TEXT UNIQUE NOT NULL,
                repo_owner TEXT NOT NULL,
                repo_name TEXT NOT NULL,
                pr_number INTEGER NOT NULL,
                commit_sha TEXT NOT NULL,
                filename TEXT NOT NULL,
                patch TEXT NOT NULL,
                message TEXT NOT NULL,
                category TEXT NOT NULL,
                severity TEXT NOT NULL,
                applied BOOLEAN DEFAULT FALSE,
                applied_at TIMESTAMPTZ,
                applied_commit_sha TEXT,
                created_at TIMESTAMPTZ DEFAULT NOW()
            )
            "#,
        )
        .execute(&db)
        .await?;

        let rules = crate::rules::RuleSet::load_from_file(&config.rules_path)?;
        let queue = TaskQueue::new(&config.redis_url)?;
        let llm_guard = LlmConcurrencyGuard::new(config.llm_max_concurrency);

        Ok(Self {
            db,
            config,
            rules,
            queue,
            llm_guard,
        })
    }
}

pub fn default_llm_top_files() -> usize {
    DEFAULT_LLM_TOP_FILES
}
