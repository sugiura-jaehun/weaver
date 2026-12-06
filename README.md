# Weaver

家族向け写真・動画共有アプリ「Tsumugi」のメディア変換ワーカーです。Rust、FFmpeg、ImageMagick/libheif を使い、写真・動画・Live Photo から閲覧用ファイルを生成します。

Mac の Docker Desktop 上で動作し、**原本は Mac の追加 SSD、変換済みファイルは hata が動く Debian 13 のディスク**に保存します。

## モジュール構成

```text
weaver/
├── AGENTS.md         # AI エージェント向け入口（guideline/ への参照）
├── guideline/        # 全体・Rust 実装・レビュー規約
└── src/
    ├── main.rs       # エントリポイント（設定検証・ハートビート起動・ジョブ処理ループ）
    ├── config.rs     # 環境変数のバリデーションと原本/変換済みディレクトリ分離チェック
    ├── storage.rs    # パストラバーサル防御・出力キー生成・.writing/fsync/rename アトミック配置
    ├── transcode.rs  # MediaKind 型と ImageMagick / FFmpeg 変換パイプライン・タイムアウト制御
    └── worker.rs     # PostgreSQL FOR UPDATE SKIP LOCKED 永続キュー処理・再試行・生存監視
```

## 役割と保存先

1. hata がアップロードされた原本を NFS 経由で Mac の追加 SSD に保存します。
2. hata が PostgreSQL の処理状態を `processing` にします。このDBレコード自体が永続ジョブです。
3. weaver がジョブを受け取り、PostgreSQL から原本の保存先を取得して変換します。
4. weaver が NFS 経由で Debian の保存フォルダへ変換結果を書き込みます。
5. すべての保存が成功したら `ready` に更新し、hata がアプリへ配信します。

weaver は HTTP サーバーを持ちません。認証、アップロード受付、閲覧用 URL の発行、ファイル配信は hata が担当します。

| 内容 | 実体の保存先（例） | weaver コンテナ内 |
|---|---|---|
| 原本 | Mac: `/Volumes/WeaverSSD/tsumugi` | `/storage`（読み取り専用） |
| 変換済み・サムネイル | Debian: `/srv/tsumugi/derived` | `/derived`（NFS、読み書き） |
| 変換中の一時ファイル | コンテナの一時領域 | `/tmp/weaver-{mediaId}` |

```text
Mac の原本 SSD
└── {familyId}/
    ├── original/{mediaId}.{元拡張子}
    └── live/{mediaId}.{元動画拡張子}

Debian の変換済みフォルダ
└── {familyId}/
    ├── processed/{mediaId}.jpg       # 写真・Live Photo の静止画
    ├── processed/{mediaId}.mp4       # 通常の動画
    ├── processed/{mediaId}.live.mp4  # Live Photo の動画
    └── thumbnails/{mediaId}.jpg
```

## 変換仕様

| 入力 | 閲覧用ファイル | サムネイル |
|---|---|---|
| 写真（JPEG / PNG / HEIC / WebP） | 長辺最大 2560px の JPEG、品質 85 | 長辺最大 640px の JPEG、品質 80 |
| 動画 | H.264 / AAC の MP4 | 先頭フレームの JPEG、640×640px 内に収まるサイズ |
| Live Photo | 閲覧用 JPEG ＋ ペア動画の MP4 | 静止画から生成した JPEG |

写真は向きを補正し、sRGB に変換します。透明部分は白背景にし、閲覧用ファイルのメタデータを除去します。アニメーション画像は先頭フレームを使用します。原本は変更しません。

動画は `libx264`、`CRF 24`、`veryfast`、`yuv420p` を使います。音声がある場合は AAC 128kbps に変換し、MP4 に `faststart` を設定します。解像度は基本的に維持し、縦横を偶数に揃えます。現在は CPU エンコードで、Mac の VideoToolbox は使用していません。

変換した Live Photo は JPEG と MP4 の組です。Apple 固有の Live Photo メタデータの維持・再構築は行わず、ito では静止画と動画を切り替えて表示します。

## 起動前の準備

- Mac に Docker Desktop を導入し、追加 SSD をマウントしてください。
- Docker Desktop のファイル共有設定で、原本フォルダにアクセスできるようにしてください。
- Mac の原本フォルダを `nfsd` で公開し、Debian の hata から書き込めるようにしてください。
- Debian の変換済みフォルダを Mac に対して NFSv4 で公開してください。
- hata 側の PostgreSQL とDBマイグレーションを先に起動・適用してください。weaver自体はRedis接続を使いません。

2台の NFS 設定、UID/GID の対応、Debian の Nginx 設定は、関連リポジトリ `tsumugi` の `docs/deployment.md` にあります。同じ親フォルダに配置した場合は `../tsumugi/docs/deployment.md` を参照してください。

Mac 側では Docker Desktop の Linux VM が Debian の NFS を直接マウントします。Mac ホストへマウントした NFS をさらに bind mount する構成ではありません。NFS が接続できなければコンテナの起動は失敗します。

## 設定と起動

このリポジトリのルートで実行します。

```sh
cp .env.example .env
```

既に `.env` がある場合はコピーせず、設定を確認してください。[設定例](.env.example)の IP・パス・パスワードを実環境に合わせて変更します。

| 変数 | 内容 |
|---|---|
| `ORIGINAL_STORAGE_HOST_PATH` | Mac の追加 SSD 上の原本フォルダ |
| `HATA_NFS_HOST` | Debian の LAN IP |
| `HATA_NFS_EXPORT` | Debian の NFS エクスポートパス |
| `STORAGE_UID` / `STORAGE_GID` | コンテナ実行用の数値 ID。Debian の保存先設定に合わせる |
| `DATABASE_URL` | hata 側の PostgreSQL 接続 URL |

URL 内のパスワードに記号を含める場合は URL エンコードしてください。Mac のログインユーザーの UID/GID とコンテナの実行 ID は別です。NFS 側の ID マッピングは配備手順に従います。

```sh
# 実際の SSD 名に置き換え、マウント済みであることを確認
diskutil info /Volumes/WeaverSSD

# 環境変数を表示せずに Compose 設定を検証
docker compose config --quiet
docker compose up -d --build
docker compose logs --tail=50 weaver
```

`weaver is waiting for image, video and Live Photo jobs` が出ればジョブ待機状態です。停止には `docker compose stop weaver` を使います。Mac のスリープ中は原本へのアクセスと変換が止まるため、常時稼働させる場合は電源設定も確認してください。

NFS サーバーやエクスポート先を変更しても、既存の Docker ボリュームの driver 設定は自動更新されません。ワーカーを停止して設定を確認し、新しいボリューム名へ切り替えてください。

## キューと状態管理

PostgreSQL の `media` テーブルが永続キューです。待機中は1秒間隔で処理待ちを探し、ジョブがある間はスリープを挟まず連続処理します（`FOR UPDATE SKIP LOCKED` により処理対象を確保）。`SIGTERM` / `SIGINT`（`docker compose stop weaver`）受信時は実行中のジョブ完了・コミットを待ってから安全に停止します。Redisリストは使いません。旧キューに残った通知は不要で、既存の `processing` レコードも自動回収します。更新時は旧weaverを停止し、hataのマイグレーションを適用してから新weaverを起動してください。

DB の `status` が `processing` のレコードだけを処理します。変換エラーは5秒後に再試行し、3回失敗すると `failed`、保存完了は `ready` に更新し、次のキーを記録します。

- `processed_key`：閲覧用画像または動画
- `thumbnail_key`：サムネイル
- `processed_paired_video_key`：Live Photo の変換済み動画

全変換が成功してから NFS 上に `.writing` ファイルとしてコピーし、同期後にリネームします。全出力の保存後に `ready` へ更新します。途中の保存失敗では一部ファイルが残る場合がありますが、hata は `ready` になるまで閲覧用 URL を公開しません。

変換から保存完了までDBトランザクションの行ロックを保持します。強制終了時はロールバックされ、再起動後に再処理されます。少なくとも1回の処理であり、クラッシュ直前に保存した出力を再生成する場合があります。クラッシュは失敗回数に加算されないため、OOM等で繰り返し落ちる場合は運用者の対応が必要です。DB接続断やNFS停止の際は復旧を待ち、単一ワーカー運用を基本にしてください。

変換コマンドごとの上限は `CONVERSION_TIMEOUT_SECONDS`（既定1800秒）。Composeでメモリ2GiB、CPU2、PID256を既定上限にし、ImageMagickにも個別制限を設定しています。必要に応じ `WEAVER_MEMORY_LIMIT` / `WEAVER_CPUS` で調整します。hard NFSのカーネルI/O待ちはコマンドのタイムアウトだけでは解除できません。

10秒ごとに原本ディレクトリの読み取りと、変換先 `.weaver-health` の書込み・同期を確認し、DBに生存時刻を記録します。hataの `/ready` は45秒以上更新がない場合503を返します。ディレクトリの存在だけではマウント先が正しいことを証明できないので、ホストのマウント確認も必要です。

既存メディアの再変換は hata 側の `media:reprocess` コマンドを使います。対象は `ready` / `failed` で、`--apply` がなければ件数と原本の存在確認のみです。`processing` のまま残ったレコードは、このコマンドの対象外です。

## 検証

Docker のテスト用イメージには Rust と変換ツールが含まれます。Mac ホストへの Rust・FFmpeg のインストールは不要です。

```sh
docker build --target test -t tsumugi-weaver-media-test .
docker run --rm tsumugi-weaver-media-test
```

テストでは JPEG / PNG / HEIC・動画・Live Photo の変換、原本の保持、変換先の分離、不正なパスや不足したペア動画の扱いを確認します。

アップロードから hata 配信までの Docker 統合テストは `tsumugi` リポジトリの `compose.test.yml` にあります。隣接リポジトリとして配置し、そちらの README の検証手順を実行してください。実サーバー間の NFS 通信とスマホでの再生は、配備先で別途確認が必要です。

## リポジトリに含めないもの

`.env`、原本・変換済みファイル、ログ、秘密鍵、`target/` は Git の管理対象外です。実際の認証情報は設定例やソースへ書き込まないでください。
