//! 環境変数からの設定読み込みと起動時バリデーション。

use anyhow::{Context, Result, bail};
use std::{env, path::PathBuf, time::Duration};
use tokio::fs;

/// 外部変換コマンド（FFmpeg / ImageMagick）の既定タイムアウト（30 分）。
pub const DEFAULT_CONVERSION_TIMEOUT_SECS: u64 = 1_800;

/// ワーカー実行に必要な検証済み設定値。
#[derive(Debug, Clone)]
pub struct Config {
    pub database_url: String,
    pub original_root: PathBuf,
    pub derived_root: PathBuf,
    pub conversion_timeout: Duration,
}

impl Config {
    /// 環境変数から設定を読み込み、必須項目と数値範囲を検証する。
    pub fn from_env() -> Result<Self> {
        let original_root = PathBuf::from(match env::var("ORIGINAL_STORAGE_ROOT") {
            Ok(value) if !value.is_empty() => value,
            _ => required_env("STORAGE_ROOT")?,
        });
        let derived_root = PathBuf::from(required_env("DERIVED_STORAGE_ROOT")?);
        let database_url = required_env("DATABASE_URL")?;

        let timeout_secs = match env::var("CONVERSION_TIMEOUT_SECONDS") {
            Ok(raw) => raw
                .parse::<u64>()
                .context("CONVERSION_TIMEOUT_SECONDS must be a positive integer")?,
            Err(_) => DEFAULT_CONVERSION_TIMEOUT_SECS,
        };
        if timeout_secs == 0 {
            bail!("CONVERSION_TIMEOUT_SECONDS must be greater than zero");
        }

        Ok(Self {
            database_url,
            original_root,
            derived_root,
            conversion_timeout: Duration::from_secs(timeout_secs),
        })
    }

    /// 原本・変換済みの両ディレクトリが存在し、かつ物理的に分離されていることを検証する。
    ///
    /// 原本 SSD へ誤って変換結果を書き込む事故を起動時点で防ぐ。
    pub async fn validate_storage_roots(&self) -> Result<()> {
        for root in [&self.original_root, &self.derived_root] {
            if !fs::metadata(root)
                .await
                .with_context(|| format!("cannot inspect storage root: {}", root.display()))?
                .is_dir()
            {
                bail!("storage is not a directory: {}", root.display());
            }
        }

        if fs::canonicalize(&self.original_root).await?
            == fs::canonicalize(&self.derived_root).await?
        {
            bail!("original and derived storage must be separate directories");
        }

        Ok(())
    }
}

fn required_env(name: &str) -> Result<String> {
    let value = env::var(name).with_context(|| format!("{name} is required"))?;
    if value.is_empty() {
        bail!("{name} must not be empty");
    }
    Ok(value)
}
