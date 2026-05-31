use redis::AsyncCommands;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tracing::{debug, info, warn};

use crate::github::PullRequestInfo;

const QUEUE_KEY: &str = "code_review_bot:task_queue";
const PROCESSING_KEY: &str = "code_review_bot:processing";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReviewTask {
    pub id: String,
    pub pr_info: PullRequestInfo,
    pub created_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Clone)]
pub struct TaskQueue {
    client: Arc<redis::Client>,
}

impl TaskQueue {
    pub fn new(redis_url: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let client = redis::Client::open(redis_url)?;
        Ok(Self {
            client: Arc::new(client),
        })
    }

    async fn get_conn(&self) -> Result<redis::aio::MultiplexedConnection, String> {
        self.client
            .get_multiplexed_async_connection()
            .await
            .map_err(|e| format!("Redis connection error: {}", e))
    }

    pub async fn enqueue(&self, task: ReviewTask) -> Result<(), String> {
        let mut conn = self.get_conn().await?;

        let task_json = serde_json::to_string(&task)
            .map_err(|e| format!("Failed to serialize task: {}", e))?;

        let _: i64 = conn
            .rpush(QUEUE_KEY, &task_json)
            .await
            .map_err(|e| format!("Failed to enqueue task: {}", e))?;

        info!(
            "Enqueued review task {} for PR #{}",
            task.id, task.pr_info.number
        );
        Ok(())
    }

    pub async fn dequeue(&self) -> Result<Option<ReviewTask>, String> {
        let mut conn = self.get_conn().await?;

        let result: Option<String> = conn
            .lpop(QUEUE_KEY, None)
            .await
            .map_err(|e| format!("Failed to dequeue task: {}", e))?;

        match result {
            Some(task_json) => {
                let task: ReviewTask = serde_json::from_str(&task_json)
                    .map_err(|e| format!("Failed to deserialize task: {}", e))?;

                let processing_json = serde_json::to_string(&task)
                    .map_err(|e| format!("Failed to serialize: {}", e))?;

                let _: i64 = conn
                    .hset(PROCESSING_KEY, &task.id, &processing_json)
                    .await
                    .map_err(|e| format!("Failed to mark task processing: {}", e))?;

                debug!(
                    "Dequeued review task {} for PR #{}",
                    task.id, task.pr_info.number
                );
                Ok(Some(task))
            }
            None => Ok(None),
        }
    }

    pub async fn complete(&self, task_id: &str) -> Result<(), String> {
        let mut conn = self.get_conn().await?;

        let _: i64 = conn
            .hdel(PROCESSING_KEY, task_id)
            .await
            .map_err(|e| format!("Failed to mark task complete: {}", e))?;

        debug!("Marked task {} as complete", task_id);
        Ok(())
    }

    pub async fn queue_depth(&self) -> Result<usize, String> {
        let mut conn = self.get_conn().await?;

        let len: i64 = conn
            .llen(QUEUE_KEY)
            .await
            .map_err(|e| format!("Failed to get queue length: {}", e))?;

        Ok(len as usize)
    }

    pub async fn processing_count(&self) -> Result<usize, String> {
        let mut conn = self.get_conn().await?;

        let count: usize = conn
            .hlen(PROCESSING_KEY)
            .await
            .map_err(|e| format!("Failed to get processing count: {}", e))?;

        Ok(count)
    }

    pub async fn requeue_stale(&self, timeout_secs: u64) -> Result<usize, String> {
        let mut conn = self.get_conn().await?;

        let all: std::collections::HashMap<String, String> = conn
            .hgetall(PROCESSING_KEY)
            .await
            .map_err(|e| format!("Failed to get processing tasks: {}", e))?;

        let now = chrono::Utc::now();
        let mut requeued = 0;

        for (task_id, task_json) in &all {
            if let Ok(task) = serde_json::from_str::<ReviewTask>(task_json) {
                let elapsed = (now - task.created_at).num_seconds();
                if elapsed > timeout_secs as i64 {
                    warn!(
                        "Requeuing stale task {} (elapsed {}s > {}s)",
                        task_id, elapsed, timeout_secs
                    );

                    let _: i64 = conn
                        .hdel(PROCESSING_KEY, task_id)
                        .await
                        .map_err(|e| format!("Failed to remove stale task: {}", e))?;

                    let _: i64 = conn
                        .rpush(QUEUE_KEY, task_json)
                        .await
                        .map_err(|e| format!("Failed to requeue stale task: {}", e))?;

                    requeued += 1;
                }
            }
        }

        if requeued > 0 {
            info!("Requeued {} stale tasks", requeued);
        }

        Ok(requeued)
    }
}
