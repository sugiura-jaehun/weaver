//! 写真・動画・Live Photo のメディア変換パイプライン。

use crate::storage::{copy_atomically, derived_key, storage_path, validate_paired_video_key};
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
        validate_paired_video_key(&media.original_key, key)?;
        let paired_input = storage_path(original_root, key)?;
        fs::metadata(&paired_input)
            .await
            .context("paired video file is missing")?;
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

    /// MediaKind の文字列パースが image / video のみ許可することを確認する。
    #[test]
    fn parses_media_kind_strictly() {
        // Given: 許可されたメディア種別と未知・空文字の入力値
        let valid_image = "image";
        let valid_video = "video";

        // When: MediaKind::try_from でそれぞれ変換を試みる
        let parsed_image = MediaKind::try_from(valid_image).unwrap();
        let parsed_video = MediaKind::try_from(valid_video).unwrap();
        let parsed_audio = MediaKind::try_from("audio");
        let parsed_empty = MediaKind::try_from("");

        // Then: image / video のみ対応する列挙値になり、それ以外はエラーになる
        assert_eq!(parsed_image, MediaKind::Image);
        assert_eq!(parsed_video, MediaKind::Video);
        assert!(parsed_audio.is_err());
        assert!(parsed_empty.is_err());
    }

    /// 変換コマンドがタイムアウト超過時にエラーを返して中断されることを確認する。
    #[tokio::test]
    async fn command_timeout() {
        // Given: 5 秒間スリープする外部コマンドと 20 ミリ秒の短いタイムアウト設定
        let short_timeout = Duration::from_millis(20);

        // When: タイムアウト付きで外部コマンドを実行する
        let error = run_timed("sleep", &["5"], short_timeout).await.unwrap_err();

        // Then: タイムアウト超過エラーが返り子プロセスが終了する
        assert!(error.to_string().contains("timed out"));
    }

    /// 複数の音声トラックを持つ動画でも先頭トラック (-map 0:a:0?) のみを取り込んで変換できることを確認する。
    #[tokio::test]
    async fn converts_video_with_multiple_audio_streams_using_first_track() -> Result<()> {
        // Given: 奇数解像度の映像トラックと 2 本の音声トラックを持つ入力動画ファイル
        let timeout = Duration::from_secs(DEFAULT_CONVERSION_TIMEOUT_SECS);
        let base = env::temp_dir().join(format!("weaver-multi-audio-test-{}", std::process::id()));
        let originals = base.join("originals");
        let derived = base.join("derived");
        let work = base.join("work");

        fs::create_dir_all(originals.join("family/original")).await?;
        fs::create_dir_all(&derived).await?;
        fs::create_dir_all(&work).await?;

        let input = originals.join("family/original/multi.mov");
        run_ffmpeg(
            &[
                "-f",
                "lavfi",
                "-i",
                "color=c=green:s=321x181:d=1",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=1",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=880:duration=1",
                "-map",
                "0:v:0",
                "-map",
                "1:a:0",
                "-map",
                "2:a:0",
                "-c:v",
                "libx264",
                "-c:a",
                "aac",
                "-shortest",
                &input.to_string_lossy(),
            ],
            timeout,
        )
        .await?;

        let media = Media {
            kind: MediaKind::Video,
            original_key: "family/original/multi.mov".into(),
            paired_video_key: None,
        };

        // When: convert_media で動画変換を実行し、出力 MP4 の音声ストリームを ffprobe で検査する
        let result = convert_media(&originals, &derived, &work, &media, timeout).await?;
        let output_path = derived.join(&result.processed);
        let probe = Command::new("ffprobe")
            .args([
                "-v",
                "error",
                "-select_streams",
                "a",
                "-show_entries",
                "stream=codec_name",
                "-of",
                "csv=p=0",
                &output_path.to_string_lossy(),
            ])
            .output()
            .await?;

        // Then: 閲覧用 MP4 が生成され、先頭の AAC 音声トラック 1 本のみに正規化されている
        assert!(fs::metadata(&output_path).await?.len() > 0);
        assert!(probe.status.success());
        let probe_stdout = String::from_utf8_lossy(&probe.stdout);
        let audio_streams: Vec<_> = probe_stdout
            .lines()
            .filter(|line| !line.is_empty())
            .collect();
        assert_eq!(audio_streams, vec!["aac"]);

        fs::remove_dir_all(base).await?;
        Ok(())
    }

    // Docker テストターゲット上で本番と同じ ImageMagick / libheif / FFmpeg を使って検証する。
    #[tokio::test]
    async fn converts_all_media_to_separate_storage() -> Result<()> {
        // Given: PNG / JPEG / HEIC / MOV / Live Photo の各原本ファイルと分離された出力先ディレクトリ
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

            // When: 各メディア種別の変換パイプラインを実行する
            let result = convert_media(&originals, &derived, &work, &media, timeout).await?;

            // Then: 原本は 1 バイトも書き換わらず、変換済み成果物のみが derived 側に出力される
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

        // Given: ペア動画ファイルが欠損している不正な Live Photo ジョブ
        let bad = Media {
            kind: MediaKind::Image,
            original_key: "family/original/photo.png".into(),
            paired_video_key: Some("family/live/missing.mov".into()),
        };

        // When: 変換パイプラインを実行する
        let bad_result = convert_media(&originals, &derived, &work, &bad, timeout).await;

        // Then: 中途半端に成功扱いせずエラーを返す
        assert!(bad_result.is_err());

        fs::remove_dir_all(base).await?;
        Ok(())
    }
}
