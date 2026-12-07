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
    /// プロセスの環境変数から設定を読み込み、必須項目と数値範囲を検証する。
    pub fn from_env() -> Result<Self> {
        Self::from_lookup(|name| env::var(name))
    }

    /// 任意の参照関数から設定を組み立てる（Rust 2024 の unsafe な環境変数書換えを避けて単体テスト可能にする）。
    pub fn from_lookup<F>(lookup: F) -> Result<Self>
    where
        F: Fn(&str) -> std::result::Result<String, env::VarError>,
    {
        let original_root = PathBuf::from(match lookup("ORIGINAL_STORAGE_ROOT") {
            Ok(value) if !value.is_empty() => value,
            _ => required_value(&lookup, "STORAGE_ROOT")?,
        });
        let derived_root = PathBuf::from(required_value(&lookup, "DERIVED_STORAGE_ROOT")?);
        let database_url = required_value(&lookup, "DATABASE_URL")?;

        let timeout_secs = match lookup("CONVERSION_TIMEOUT_SECONDS") {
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

fn required_value<F>(lookup: &F, name: &str) -> Result<String>
where
    F: Fn(&str) -> std::result::Result<String, env::VarError>,
{
    let value = lookup(name).with_context(|| format!("{name} is required"))?;
    if value.is_empty() {
        bail!("{name} must not be empty");
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn lookup_from(pairs: &[(&str, &str)]) -> impl Fn(&str) -> std::result::Result<String, env::VarError> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect();
        move |key| map.get(key).cloned().ok_or(env::VarError::NotPresent)
    }

    /// 必須環境変数が揃っている場合に既定タイムアウト付きで正しく読み込めることを確認する。
    #[test]
    fn loads_valid_config_with_default_timeout() {
        // Given: 必須のストレージ・DB 環境変数のみを設定した参照マップ
        let env = lookup_from(&[
            ("ORIGINAL_STORAGE_ROOT", "/storage"),
            ("DERIVED_STORAGE_ROOT", "/derived"),
            ("DATABASE_URL", "postgres://user:pass@localhost:5432/db"),
        ]);

        // When: 環境変数から Config を構築する
        let cfg = Config::from_lookup(env).unwrap();

        // Then: 各パスと既定タイムアウト (1800 秒) が正しく設定される
        assert_eq!(cfg.original_root, PathBuf::from("/storage"));
        assert_eq!(cfg.derived_root, PathBuf::from("/derived"));
        assert_eq!(
            cfg.conversion_timeout,
            Duration::from_secs(DEFAULT_CONVERSION_TIMEOUT_SECS)
        );
    }

    /// 旧環境変数 STORAGE_ROOT が ORIGINAL_STORAGE_ROOT へフォールバックされることを確認する。
    #[test]
    fn falls_back_to_legacy_storage_root() {
        // Given: 旧環境変数 STORAGE_ROOT と明示的なタイムアウト秒数を設定した参照マップ
        let env = lookup_from(&[
            ("STORAGE_ROOT", "/legacy"),
            ("DERIVED_STORAGE_ROOT", "/derived"),
            ("DATABASE_URL", "postgres://user:pass@localhost:5432/db"),
            ("CONVERSION_TIMEOUT_SECONDS", "600"),
        ]);

        // When: 環境変数から Config を構築する
        let cfg = Config::from_lookup(env).unwrap();

        // Then: original_root に旧変数の値が使われ、指定した 600 秒タイムアウトが反映される
        assert_eq!(cfg.original_root, PathBuf::from("/legacy"));
        assert_eq!(cfg.conversion_timeout, Duration::from_secs(600));
    }

    /// 必須環境変数の不足や 0 秒・非数値のタイムアウトを拒否することを確認する。
    #[test]
    fn rejects_missing_env_or_invalid_timeout() {
        // Given: DATABASE_URL 欠落・タイムアウト 0 秒・非数値タイムアウトの 3 種類の不正設定
        let missing_db = lookup_from(&[
            ("ORIGINAL_STORAGE_ROOT", "/storage"),
            ("DERIVED_STORAGE_ROOT", "/derived"),
        ]);
        let zero_timeout = lookup_from(&[
            ("ORIGINAL_STORAGE_ROOT", "/storage"),
            ("DERIVED_STORAGE_ROOT", "/derived"),
            ("DATABASE_URL", "postgres://user:pass@localhost:5432/db"),
            ("CONVERSION_TIMEOUT_SECONDS", "0"),
        ]);
        let non_numeric_timeout = lookup_from(&[
            ("ORIGINAL_STORAGE_ROOT", "/storage"),
            ("DERIVED_STORAGE_ROOT", "/derived"),
            ("DATABASE_URL", "postgres://user:pass@localhost:5432/db"),
            ("CONVERSION_TIMEOUT_SECONDS", "abc"),
        ]);

        // When: それぞれの不正設定で Config 構築を試みる
        let res_missing = Config::from_lookup(missing_db);
        let res_zero = Config::from_lookup(zero_timeout);
        let res_nan = Config::from_lookup(non_numeric_timeout);

        // Then: いずれも起動前のバリデーションエラーとして拒否される
        assert!(res_missing.is_err());
        assert!(res_zero.is_err());
        assert!(res_nan.is_err());
    }

    /// 原本と変換先が同一ディレクトリ、または未作成ディレクトリの場合に起動前検証で拒否することを確認する。
    #[tokio::test]
    async fn validates_distinct_existing_storage_roots() -> Result<()> {
        // Given: 物理的に分離された 2 つの実在ディレクトリと、同一・未作成の各異常パターン
        let base = env::temp_dir().join(format!("weaver-config-test-{}", std::process::id()));
        let dir_a = base.join("a");
        let dir_b = base.join("b");
        fs::create_dir_all(&dir_a).await?;
        fs::create_dir_all(&dir_b).await?;

        let valid = Config {
            database_url: "postgres://localhost/db".into(),
            original_root: dir_a.clone(),
            derived_root: dir_b.clone(),
            conversion_timeout: Duration::from_secs(60),
        };
        let same_dir = Config {
            derived_root: dir_a.clone(),
            ..valid.clone()
        };
        let missing_dir = Config {
            derived_root: base.join("missing"),
            ..valid.clone()
        };

        // When: 各設定に対してディレクトリ検証を実行する
        let ok_res = valid.validate_storage_roots().await;
        let same_res = same_dir.validate_storage_roots().await;
        let missing_res = missing_dir.validate_storage_roots().await;

        // Then: 分離された実在ディレクトリのみ成功し、同一・未作成ディレクトリは拒否される
        assert!(ok_res.is_ok());
        assert!(same_res.is_err());
        assert!(missing_res.is_err());

        fs::remove_dir_all(base).await?;
        Ok(())
    }
}
