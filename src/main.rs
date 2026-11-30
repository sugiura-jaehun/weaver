//! Tsumugi メディア変換ワーカー（weaver）のエントリポイント。
//!
//! PostgreSQL の `media` テーブルを永続ジョブキューとして監視し、
//! 原本ストレージ（読み取り専用）から変換済みストレージ（NFS）へ閲覧用ファイルを生成する。

mod config;
mod storage;
mod transcode;
mod worker;

use anyhow::Result;
use config::Config;
use sqlx::PgPool;
use worker::{POLL_INTERVAL, process_next_job, spawn_heartbeat};

#[tokio::main]
async fn main() -> Result<()> {
    let config = Config::from_env()?;
    config.validate_storage_roots().await?;

    let pool = PgPool::connect(&config.database_url).await?;
    spawn_heartbeat(pool.clone(), config.clone());

    println!("weaver is waiting for image, video and Live Photo jobs");

    loop {
        if let Err(error) = process_next_job(&pool, &config).await {
            eprintln!("media job failed: {error:#}");
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
}
