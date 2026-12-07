//! PostgreSQL 永続ジョブキューの処理ループとヘルスチェックハートビート。

use crate::{
    config::Config,
    transcode::{Media, MediaKind, convert_media},
};
use anyhow::{Context, Result};
use sqlx::PgPool;
use std::{env, time::Duration};
use tokio::{fs, task::JoinHandle};

/// 同一メディアに対する最大試行回数（3 回失敗で `failed` へ遷移する）。
const MAX_CONVERSION_ATTEMPTS: i32 = 3;

/// ワーカーの生存確認プローブ間隔。hata `/ready` は 45 秒以内の更新を正常とみなす。
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(10);

/// 処理対象ジョブの探索間隔（キューが空のときおよびエラー時のみ待機する）。
pub const POLL_INTERVAL: Duration = Duration::from_secs(1);

// tests/recovery.sh が pg_stat_activity 上で `SELECT id, kind,%` を監視するため、
// 先頭プレフィックスを維持する。
const CLAIM_NEXT_JOB_SQL: &str = "SELECT id, kind, original_key, paired_video_key, conversion_attempts \
    FROM media \
    WHERE status = 'processing' AND conversion_next_at <= now() \
    ORDER BY conversion_next_at \
    FOR UPDATE SKIP LOCKED \
    LIMIT 1";

const MARK_READY_SQL: &str = "UPDATE media \
    SET status = 'ready', \
        processed_key = $1, \
        thumbnail_key = $2, \
        processed_paired_video_key = $3, \
        updated_at = now() \
    WHERE id = $4";

const RECORD_FAILURE_SQL: &str = "UPDATE media \
    SET status = CASE WHEN $2 >= $3 THEN 'failed' ELSE 'processing' END, \
        conversion_attempts = $2, \
        conversion_next_at = now() + interval '5 seconds', \
        updated_at = now() \
    WHERE id = $1";

const UPSERT_HEARTBEAT_SQL: &str = "INSERT INTO worker_health (id, seen_at) \
    VALUES ('weaver', now()) \
    ON CONFLICT (id) DO UPDATE SET seen_at = now()";

/// 原本の読み取りと変換先への書き込み・同期を定期検査し、DB へ生存時刻を記録するバックグラウンドタスクを起動する。
pub fn spawn_heartbeat(pool: PgPool, config: Config) -> JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            let probe = async {
                fs::read_dir(&config.original_root)
                    .await
                    .context("cannot read original storage directory")?
                    .next_entry()
                    .await
                    .context("cannot iterate original storage directory")?;

                let health_file = config.derived_root.join(".weaver-health");
                fs::write(&health_file, b"ok")
                    .await
                    .context("cannot write .weaver-health to derived storage")?;
                fs::OpenOptions::new()
                    .write(true)
                    .open(&health_file)
                    .await?
                    .sync_all()
                    .await
                    .context("cannot fsync .weaver-health on derived storage")?;

                sqlx::query(UPSERT_HEARTBEAT_SQL)
                    .execute(&pool)
                    .await
                    .context("cannot update worker_health in database")?;
                Ok::<_, anyhow::Error>(())
            };

            // hard マウントの NFS が停止してハングした場合でも、検査タスクを多重起動させないよう逐次 await する。
            if let Err(error) = probe.await {
                eprintln!("weaver heartbeat check failed: {error:#}");
            }
            tokio::time::sleep(HEARTBEAT_INTERVAL).await;
        }
    })
}

/// 永続キューから 1 件の変換ジョブを行ロック付きで確保し、変換・公開・状態更新を実行する。
///
/// - ジョブを 1 件処理して `ready` に遷移させた場合は `Ok(true)`、処理待ちジョブがない場合は `Ok(false)` を返す。
/// - 変換と公開が完了するまでトランザクションの行ロックを保持するため、処理中にワーカーが
///   強制終了された場合でも自動的にロールバックされ、再起動後に安全に再処理される。
pub async fn process_next_job(pool: &PgPool, config: &Config) -> Result<bool> {
    let mut tx = pool.begin().await?;
    let Some((media_id, raw_kind, original_key, paired_video_key, attempts)) =
        sqlx::query_as::<_, (uuid::Uuid, String, String, Option<String>, i32)>(CLAIM_NEXT_JOB_SQL)
            .fetch_optional(&mut *tx)
            .await?
    else {
        return Ok(false);
    };

    let workdir = env::temp_dir().join(format!("weaver-{media_id}"));
    let conversion_result = async {
        let kind = MediaKind::try_from(raw_kind.as_str())?;
        let media = Media {
            kind,
            original_key,
            paired_video_key,
        };

        fs::create_dir_all(&workdir).await?;
        let derived = convert_media(
            &config.original_root,
            &config.derived_root,
            &workdir,
            &media,
            config.conversion_timeout,
        )
        .await?;

        sqlx::query(MARK_READY_SQL)
            .bind(derived.processed)
            .bind(derived.thumbnail)
            .bind(derived.paired_video)
            .bind(media_id)
            .execute(&mut *tx)
            .await?;

        Ok::<_, anyhow::Error>(())
    }
    .await;

    fs::remove_dir_all(&workdir).await.ok();

    if let Err(error) = conversion_result {
        sqlx::query(RECORD_FAILURE_SQL)
            .bind(media_id)
            .bind(attempts + 1)
            .bind(MAX_CONVERSION_ATTEMPTS)
            .execute(&mut *tx)
            .await
            .context("failed to record media conversion failure")?;
        tx.commit().await?;
        return Err(error);
    }

    tx.commit().await?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// tsumugi/tests/recovery.sh が pg_stat_activity 上で監視するクエリ先頭プレフィックスを維持していることを確認する。
    #[test]
    fn preserves_recovery_test_sql_prefix_and_retry_constants() {
        // Given: hata 側の監視閾値 (45 秒) と復旧テストが期待する SQL 先頭文字列
        let readiness_window = Duration::from_secs(45);
        let expected_sql_prefix = "SELECT id, kind,";

        // When: ワーカー定義の SQL 定数およびリトライ・心拍設定値を参照する
        let claim_sql = CLAIM_NEXT_JOB_SQL;
        let max_attempts = MAX_CONVERSION_ATTEMPTS;
        let heartbeat = HEARTBEAT_INTERVAL;

        // Then: リポジトリ横断の監視・行ロック・再試行上限の契約をすべて満たしている
        assert!(claim_sql.starts_with(expected_sql_prefix));
        assert!(claim_sql.contains("FOR UPDATE SKIP LOCKED"));
        assert_eq!(max_attempts, 3);
        assert!(heartbeat < readiness_window);
    }
}
