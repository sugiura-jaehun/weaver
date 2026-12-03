//! 写真・動画・Live Photo のメディア変換パイプライン。

use crate::storage::{copy_atomically, derived_key, storage_path};
use anyhow::{Context, Result, bail};
use std::{path::Path, time::Duration};
use tokio::{fs, process::Command};

/// DB の `media.kind` に対応する型安全なメディア種別。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaKind {
    Image,
    Video,
}

impl TryFrom<&str> for MediaKind {
    type Error = anyhow::Error;

    fn try_from(value: &str) -> Result<Self> {
        match value {
            "image" => Ok(Self::Image),
            "video" => Ok(Self::Video),
            _ => bail!("unsupported media kind: {value}"),
        }
    }
}

/// 変換ジョブの入力メタデータ。
#[derive(Debug)]
pub struct Media {
    pub kind: MediaKind,
    pub original_key: String,
    pub paired_video_key: Option<String>,
}

/// 変換完了後に変換済みストレージへ公開されたキー群。
#[derive(Debug)]
pub struct Derived {
    pub processed: String,
    pub thumbnail: String,
    pub paired_video: Option<String>,
}

/// 原本ファイルを読み取り専用で参照し、閲覧用ファイル・サムネイル・Live Photo 動画を生成する。
///
/// 全成果物の生成が一時ディレクトリ内で成功した場合に限り、変換済みストレージへ
/// アトミック配置（`.writing` → `sync_all` → `rename`）を行う。
pub async fn convert_media(
    original_root: &Path,
    derived_root: &Path,
    workdir: &Path,
    media: &Media,
    timeout: Duration,
) -> Result<Derived> {
    let input = storage_path(original_root, &media.original_key)?;
    fs::metadata(&input)
        .await
        .context("original file is missing")?;

    let is_video = media.kind == MediaKind::Video;
    let output = workdir.join(if is_video { "video.mp4" } else { "photo.jpg" });
    let thumbnail = workdir.join("thumbnail.jpg");

    if is_video {
        convert_video(&input, &output, timeout).await?;
        extract_video_thumbnail(&output, &thumbnail, timeout).await?;
    } else {
        // ImageMagick + libheif で HEIC / JPEG / PNG / WebP を統一的にデコードする。
        convert_image(&input, &output, "2560x2560>", "85", timeout).await?;
        convert_image(&output, &thumbnail, "640x640>", "80", timeout).await?;
    }

    let paired_output = workdir.join("paired.mp4");
    let paired_video = if let Some(key) = &media.paired_video_key {
        if is_video {
            bail!("only images may have a paired video");
        }
        let paired_input = storage_path(original_root, key)?;
        convert_video(&paired_input, &paired_output, timeout).await?;
        Some(derived_key(&media.original_key, "processed", "live.mp4")?)
    } else {
        None
    };

    let derived = Derived {
        processed: derived_key(
            &media.original_key,
            "processed",
            if is_video { "mp4" } else { "jpg" },
        )?,
        thumbnail: derived_key(&media.original_key, "thumbnails", "jpg")?,
        paired_video,
    };

    // 変換工程がすべて完了した後にのみ hata 側の NFS フォルダへ書き込む。
    copy_atomically(&output, &storage_path(derived_root, &derived.processed)?).await?;
    copy_atomically(&thumbnail, &storage_path(derived_root, &derived.thumbnail)?).await?;
    if let Some(key) = &derived.paired_video {
        copy_atomically(&paired_output, &storage_path(derived_root, key)?).await?;
    }

    Ok(derived)
}

async fn convert_image(
    input: &Path,
    output: &Path,
    size: &str,
    quality: &str,
    timeout: Duration,
) -> Result<()> {
    let input_frame = format!("{}[0]", input.display());
    let output_path = output.to_string_lossy();

    run_timed(
        "convert",
        &[
            &input_frame,
            "-auto-orient",
            "-colorspace",
            "sRGB",
            "-thumbnail",
            size,
            "-background",
            "white",
            "-alpha",
            "remove",
            "-alpha",
            "off",
            "-strip",
            "-quality",
            quality,
            &output_path,
        ],
        timeout,
    )
    .await
}

async fn convert_video(input: &Path, output: &Path, timeout: Duration) -> Result<()> {
    let input_path = input.to_string_lossy();
    let output_path = output.to_string_lossy();

    run_ffmpeg(
        &[
            "-i",
            &input_path,
            "-map",
            "0:v:0",
            // iPhone 動画の 2 本目に入る空間オーディオ (apac) など未対応コーデックを除外し、
            // 先頭の互換音声トラックのみを任意マップする。
            "-map",
            "0:a:0?",
            // H.264 / yuv420p は偶数解像度を要求するため端数を切り捨てる。
            "-vf",
            "scale=trunc(iw/2)*2:trunc(ih/2)*2",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-preset",
            "veryfast",
            "-crf",
            "24",
            // ストリーミング再生・HTTP Range シークを高速化するため moov アトムを先頭へ配置する。
            "-movflags",
            "+faststart",
            "-c:a",
            "aac",
            "-b:a",
            "128k",
            &output_path,
        ],
        timeout,
    )
    .await
}

async fn extract_video_thumbnail(video: &Path, thumbnail: &Path, timeout: Duration) -> Result<()> {
    let video_path = video.to_string_lossy();
    let thumbnail_path = thumbnail.to_string_lossy();

    run_ffmpeg(
        &[
            "-i",
            &video_path,
            "-frames:v",
            "1",
            "-vf",
            "scale=640:640:force_original_aspect_ratio=decrease",
            "-q:v",
            "3",
            &thumbnail_path,
        ],
        timeout,
    )
    .await
}

async fn run_ffmpeg(args: &[&str], timeout: Duration) -> Result<()> {
    let mut full_args = vec!["-y", "-hide_banner", "-loglevel", "error"];
    full_args.extend_from_slice(args);
    run_timed("ffmpeg", &full_args, timeout).await
}

/// タイムアウト付きで外部コマンドを実行し、超過時は子プロセスを確実に終了させる。
pub async fn run_timed(program: &str, args: &[&str], timeout: Duration) -> Result<()> {
    let mut command = Command::new(program);
    command.args(args).kill_on_drop(true);

    let output = tokio::time::timeout(timeout, command.output())
        .await
        .context("conversion command timed out")?
        .with_context(|| format!("cannot run {program}"))?;

    if !output.status.success() {
        bail!("{program}: {}", String::from_utf8_lossy(&output.stderr));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::DEFAULT_CONVERSION_TIMEOUT_SECS;
    use std::env;

    #[tokio::test]
    async fn command_timeout() {
        let error = run_timed("sleep", &["5"], Duration::from_millis(20))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("timed out"));
    }

    // Docker テストターゲット上で本番と同じ ImageMagick / libheif / FFmpeg を使って検証する。
    #[tokio::test]
    async fn converts_all_media_to_separate_storage() -> Result<()> {
        let timeout = Duration::from_secs(DEFAULT_CONVERSION_TIMEOUT_SECS);
        let base = env::temp_dir().join(format!("weaver-test-{}", std::process::id()));
        let originals = base.join("originals");
        let derived = base.join("derived");
        let work = base.join("work");

        fs::create_dir_all(originals.join("family/original")).await?;
        fs::create_dir_all(originals.join("family/live")).await?;
        fs::create_dir_all(&derived).await?;
        fs::create_dir_all(&work).await?;

        let png = originals.join("family/original/photo.png");
        run_timed(
            "convert",
            &[
                "-size",
                "2701x1001",
                "gradient:red-blue",
                &png.to_string_lossy(),
            ],
            timeout,
        )
        .await?;

        let heic = originals.join("family/original/photo.heic");
        run_timed(
            "convert",
            &[&png.to_string_lossy(), &heic.to_string_lossy()],
            timeout,
        )
        .await?;

        let jpg = originals.join("family/original/photo.jpeg");
        run_timed(
            "convert",
            &[&png.to_string_lossy(), &jpg.to_string_lossy()],
            timeout,
        )
        .await?;

        let video = originals.join("family/original/video.mov");
        run_ffmpeg(
            &[
                "-f",
                "lavfi",
                "-i",
                "color=c=blue:s=320x180:d=1",
                "-c:v",
                "libx264",
                &video.to_string_lossy(),
            ],
            timeout,
        )
        .await?;
        fs::copy(&video, originals.join("family/live/photo.mov")).await?;

        for (key, kind, paired) in [
            ("family/original/photo.png", MediaKind::Image, None),
            ("family/original/photo.jpeg", MediaKind::Image, None),
            (
                "family/original/photo.heic",
                MediaKind::Image,
                Some("family/live/photo.mov"),
            ),
            ("family/original/video.mov", MediaKind::Video, None),
        ] {
            let before = fs::read(originals.join(key)).await?;
            let media = Media {
                kind,
                original_key: key.into(),
                paired_video_key: paired.map(str::to_owned),
            };

            let result = convert_media(&originals, &derived, &work, &media, timeout).await?;
            assert_eq!(
                before,
                fs::read(originals.join(key)).await?,
                "original must remain unchanged"
            );

            for output in [
                Some(result.processed),
                Some(result.thumbnail),
                result.paired_video,
            ]
            .into_iter()
            .flatten()
            {
                assert!(fs::metadata(derived.join(&output)).await?.len() > 0);
                assert!(
                    !originals.join(output).exists(),
                    "derived files must only exist on hata storage"
                );
            }
        }

        let bad = Media {
            kind: MediaKind::Image,
            original_key: "family/original/photo.png".into(),
            paired_video_key: Some("family/live/missing.mov".into()),
        };
        assert!(
            convert_media(&originals, &derived, &work, &bad, timeout)
                .await
                .is_err()
        );

        fs::remove_dir_all(base).await?;
        Ok(())
    }
}
