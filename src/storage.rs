//! ストレージパス解決・出力キー生成・NFS 向けアトミック配置。

use anyhow::{Context, Result, bail};
use std::path::{Component, Path, PathBuf};
use tokio::fs;

/// 論理ストレージキーを物理パスへ解決する。
///
/// 絶対パスや `..` を含む不正キーを拒否し、指定ルート配下へのアクセスのみ許可する。
pub fn storage_path(root: &Path, key: &str) -> Result<PathBuf> {
    let relative = Path::new(key);
    if key.is_empty()
        || relative.is_absolute()
        || relative
            .components()
            .any(|part| !matches!(part, Component::Normal(_)))
    {
        bail!("invalid storage key: {key}");
    }
    Ok(root.join(relative))
}

/// 原本キー (`{familyId}/original/{mediaId}.{ext}`) から変換済み出力キーを生成する。
pub fn derived_key(original: &str, directory: &str, extension: &str) -> Result<String> {
    let parts: Vec<_> = original.split('/').collect();
    if parts.len() != 3
        || parts[1] != "original"
        || parts
            .iter()
            .any(|part| part.is_empty() || *part == "." || *part == "..")
    {
        bail!("invalid original key: {original}");
    }

    Ok(
        Path::new(&format!("{}/{}/{}", parts[0], directory, parts[2]))
            .with_extension(extension)
            .to_string_lossy()
            .into_owned(),
    )
}

/// Live Photo のペア動画キーが原本キーと同一家族かつ `live` カテゴリであることを検証する。
pub fn validate_paired_video_key(original_key: &str, paired_key: &str) -> Result<()> {
    let original_parts: Vec<_> = original_key.split('/').collect();
    let paired_parts: Vec<_> = paired_key.split('/').collect();

    if original_parts.len() != 3
        || original_parts[1] != "original"
        || paired_parts.len() != 3
        || paired_parts[1] != "live"
        || paired_parts[0] != original_parts[0]
        || paired_parts
            .iter()
            .any(|part| part.is_empty() || *part == "." || *part == "..")
    {
        bail!("invalid paired video key: {paired_key}");
    }

    Ok(())
}

/// 変換済みファイルを `.writing` 一時ファイルへ書き出し、`fsync` 後にリネーム配置する。
///
/// NFS 経由の書き込み途中で障害が発生しても、不完全なファイルが公開名で残らないようにする。
pub async fn copy_atomically(source: &Path, target: &Path) -> Result<()> {
    let parent = target
        .parent()
        .context("storage target has no parent directory")?;
    let file_name = target
        .file_name()
        .context("storage target has no file name")?;

    fs::create_dir_all(parent).await?;

    let temporary = target.with_file_name(format!("{}.writing", file_name.to_string_lossy()));
    let result = async {
        fs::copy(source, &temporary).await?;
        fs::OpenOptions::new()
            .write(true)
            .open(&temporary)
            .await?
            .sync_all()
            .await?;
        fs::rename(&temporary, target).await?;
        Ok::<_, anyhow::Error>(())
    }
    .await;

    if result.is_err() {
        fs::remove_file(&temporary).await.ok();
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env;

    /// 正常なキー変換とパストラバーサル・許可外カテゴリの拒否を確認する。
    #[test]
    fn validates_and_builds_storage_keys() {
        // Given: ストレージルートと正常・異常それぞれのキー入力群
        let root = Path::new("/storage");

        // When: 変換済みキー生成・物理パス解決・ペア動画キー検証を実行する
        let live_key = derived_key("family/original/id.HEIC", "processed", "live.mp4").unwrap();
        let thumb_key = derived_key("family/original/id.PNG", "thumbnails", "jpg").unwrap();
        let same_family_pair =
            validate_paired_video_key("family-a/original/id.heic", "family-a/live/id.mov");
        let cross_family_pair =
            validate_paired_video_key("family-a/original/id.heic", "family-b/live/id.mov");
        let wrong_category_pair =
            validate_paired_video_key("family-a/original/id.heic", "family-a/original/id.mov");

        // Then: 正規のキーのみ変換・許可され、トラバーサルや他家族・異カテゴリ参照はすべて拒否される
        assert_eq!(live_key, "family/processed/id.live.mp4");
        assert_eq!(thumb_key, "family/thumbnails/id.jpg");
        assert!(derived_key("../original/id.jpg", "processed", "jpg").is_err());
        assert!(derived_key("family/live/id.mov", "processed", "mp4").is_err());
        assert!(derived_key("family/original", "processed", "jpg").is_err());
        assert!(storage_path(root, "../secret").is_err());
        assert!(storage_path(root, "/secret").is_err());
        assert!(storage_path(root, "./secret").is_err());
        assert!(storage_path(root, "").is_err());
        assert!(same_family_pair.is_ok());
        assert!(cross_family_pair.is_err());
        assert!(wrong_category_pair.is_err());
    }

    /// アトミック配置が親ディレクトリを作成して配置し、一時ファイル (.writing) を残さないことを確認する。
    #[tokio::test]
    async fn copies_atomically_and_cleans_up_on_error() -> Result<()> {
        // Given: 変換済みバイト列を持つ一時ソースファイルと未作成のネスト先パス
        let base = env::temp_dir().join(format!("weaver-storage-test-{}", std::process::id()));
        let source = base.join("src.jpg");
        let target = base.join("nested/dir/out.jpg");
        let failed_target = base.join("nested/dir/failed.jpg");
        fs::create_dir_all(&base).await?;
        fs::write(&source, b"converted-image-bytes").await?;

        // When: 正常ソースと存在しない欠損ソースの双方でアトミック配置を実行する
        copy_atomically(&source, &target).await?;
        let failed_copy = copy_atomically(&base.join("missing.jpg"), &failed_target).await;

        // Then: 正常時は親ディレクトリごと配置され、成功・失敗いずれでも .writing 一時ファイルが残らない
        assert_eq!(fs::read(&target).await?, b"converted-image-bytes");
        assert!(!base.join("nested/dir/out.jpg.writing").exists());
        assert!(failed_copy.is_err());
        assert!(!failed_target.exists());
        assert!(!base.join("nested/dir/failed.jpg.writing").exists());

        fs::remove_dir_all(base).await?;
        Ok(())
    }
}
