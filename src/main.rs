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
use tokio::sync::watch;
use worker::{POLL_INTERVAL, process_next_job, spawn_heartbeat};

#[tokio::main]
async fn main() -> Result<()> {
    let config = Config::from_env()?;
    config.validate_storage_roots().await?;

    let pool = PgPool::connect(&config.database_url).await?;
    let heartbeat = spawn_heartbeat(pool.clone(), config.clone());
    let mut shutdown_rx = spawn_shutdown_listener();

    println!("weaver is waiting for image, video and Live Photo jobs");

    // 実行中のジョブはトランザクション完了まで中断せず、ジョブ境界または待機中に安全停止する。
    while !*shutdown_rx.borrow_and_update() {
        match process_next_job(&pool, &config).await {
            Ok(true) => {
                // 複数枚の連続アップロード時はスリープを挟まず次のジョブを即座に処理する。
                continue;
            }
            Ok(false) => {}
            Err(error) => {
                eprintln!("media job failed: {error:#}");
            }
        }

        if *shutdown_rx.borrow_and_update() {
            break;
        }

        tokio::select! {
            _ = tokio::time::sleep(POLL_INTERVAL) => {}
            _ = shutdown_rx.changed() => break,
        }
    }

    println!("weaver shutting down gracefully");
    heartbeat.abort();
    pool.close().await;
    Ok(())
}

fn spawn_shutdown_listener() -> watch::Receiver<bool> {
    let (tx, rx) = watch::channel(false);
    tokio::spawn(async move {
        wait_for_shutdown_signal().await;
        let _ = tx.send(true);
    });
    rx
}

async fn wait_for_shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut sigterm) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = sigterm.recv() => {}
                }
            }
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
